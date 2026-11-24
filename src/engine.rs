//! High-level indexing and retrieval service.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::Config;
use crate::context;
use crate::embedder::{self, Embedder};
use crate::error::{Error, Result};
use crate::fusion::{self, PlaneResults};
use crate::indexer;
use crate::planes::{authority, lexical, recency, semantic, structural};
use crate::planner;
use crate::service_state;
use crate::store::{GenerationManifest, Store};
use crate::types::{
    ContextPack, HealthInfo, PlaneHit, QueryOptions, QueryPlan, StatusInfo, WorkPlan,
};

#[path = "update.rs"]
mod checkpoint_update;
#[path = "plan_engine.rs"]
mod plan_engine;
#[path = "private_index.rs"]
mod private_index;

/// Stateful local engine. The index itself remains disposable and file-derived.
pub struct Engine {
    project_root: PathBuf,
    config: Config,
    store: Store,
    embedder: Box<dyn Embedder>,
    reranker: Option<crate::reranker::Reranker>,
    started_at_unix_ms: i64,
    query_count: AtomicU64,
    embedded_files: AtomicU64,
    error_count: AtomicU64,
    mutation_guard: Mutex<()>,
    active_job: Mutex<Option<ActiveJob>>,
    recent_job: Mutex<Option<crate::types::JobReceipt>>,
}

impl Engine {
    pub fn open(project_root: impl AsRef<Path>, config: Config) -> Result<Self> {
        config.validate()?;
        let embedder = embedder::build(&config.embedding)?;
        Self::open_with_embedder(project_root, config, embedder)
    }

    /// Open a finite reader using checkpoint-prepared query assets where available.
    pub fn open_query(project_root: impl AsRef<Path>, config: Config) -> Result<Self> {
        let store = Store::with_backend(
            config
                .indexing
                .state_root
                .as_deref()
                .unwrap_or(project_root.as_ref()),
            config.indexing.store == "light",
        );
        if store.is_light()
            && matches!(
                config.embedding.backend,
                crate::config::EmbeddingBackendKind::Static
            )
        {
            if let Ok(backend) = crate::prepared_query::PreparedEmbedder::open(&store.light_path())
            {
                if config.embedding.model_blake3.as_ref().is_none_or(|pin| {
                    backend.status().model_blake3.as_deref() == Some(pin.as_str())
                }) {
                    return Self::open_with_embedder(project_root, config, Box::new(backend));
                }
            }
        }
        Self::open(project_root, config)
    }
    /// Open with an explicitly supplied local backend (also enables counting tests).
    pub fn open_with_embedder(
        project_root: impl AsRef<Path>,
        config: Config,
        embedder: Box<dyn Embedder>,
    ) -> Result<Self> {
        config.validate()?;
        let root = std::fs::canonicalize(project_root.as_ref()).map_err(|source| Error::Io {
            path: project_root.as_ref().to_path_buf(),
            source,
        })?;
        let reranker = crate::reranker::Reranker::build(&config.rerank)?;
        Ok(Self {
            store: Store::with_backend(
                config.indexing.state_root.as_deref().unwrap_or(&root),
                config.indexing.store == "light",
            ),
            project_root: root,
            config,
            embedder,
            reranker,
            started_at_unix_ms: now_unix_ms(),
            query_count: AtomicU64::new(0),
            embedded_files: AtomicU64::new(0),
            error_count: AtomicU64::new(0),
            mutation_guard: Mutex::new(()),
            active_job: Mutex::new(None),
            recent_job: Mutex::new(None),
        })
    }

    #[must_use]
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn plan_sync(&self) -> Result<WorkPlan> {
        let roots = indexer::configured_roots(&self.project_root, &self.config)?;
        self.measured_plan(&roots, "sync")
    }

    pub fn plan_index(&self, path: &Path) -> Result<WorkPlan> {
        indexer::plan(
            &self.project_root,
            &self.config,
            &[path.to_path_buf()],
            "index",
            self.store.active_generation_id()?,
        )
    }

    /// Rebuild all configured roots and atomically activate the result.
    pub fn sync(&self) -> Result<GenerationManifest> {
        let meter = crate::store::CostMeter::start();
        let manifest = self.sync_inner()?;
        let receipt = self.recent_job_receipt()?;
        let embedded = receipt.as_ref().map_or(0, |r| r.embedded);
        let manifest = self.store.record_cost(
            manifest,
            meter.finish(
                embedded,
                self.embedded_files.load(Ordering::Relaxed),
                self.embedder.identity(),
            ),
        )?;
        self.sync_words(&manifest)?;
        Ok(manifest)
    }

    fn sync_inner(&self) -> Result<GenerationManifest> {
        let operation = self.begin_mutation("sync")?;
        self.ensure_mutation_allowed()?;
        let roots = indexer::configured_roots(&self.project_root, &self.config)?;
        let plan = if self.config.indexing.policy_v2 {
            self.measured_plan(&roots, "sync")?
        } else {
            indexer::plan(
                &self.project_root,
                &self.config,
                &roots,
                "sync",
                self.store.active_generation_id()?,
            )?
        };
        if plan.blocked {
            return Err(Error::Config(plan.reasons.join("; ")));
        }
        let prepared = indexer::prepare(&self.project_root, &self.config, &roots)?;
        if self.store.is_light() {
            return self.sync_light(&operation, prepared);
        }
        let embeddings = self
            .store
            .load_current()?
            .filter(|current| {
                self.ensure_embedding_compatible(&current.manifest).is_ok()
                    && current.manifest.embedding_reuse_identity.as_ref()
                        == Some(&self.embedding_reuse_identity())
            })
            .map_or_else(BTreeMap::new, |current| current.embeddings);
        self.commit_with_omissions(
            &operation,
            prepared.files,
            prepared.chunks,
            embeddings,
            prepared.omissions,
            prepared.policy_census,
        )
    }

    /// Replace a file or directory subtree while retaining unaffected records.
    pub fn index_path(&self, path: &Path) -> Result<GenerationManifest> {
        let meter = crate::store::CostMeter::start();
        let manifest = self.index_path_inner(path)?;
        let receipt = self.recent_job_receipt()?;
        let embedded = receipt.as_ref().map_or(0, |r| r.embedded);
        let manifest = self.store.record_cost(
            manifest,
            meter.finish(
                embedded,
                self.embedded_files.load(Ordering::Relaxed),
                self.embedder.identity(),
            ),
        )?;
        if self.store.is_light() {
            crate::light_store::LightStore::open(&self.store.light_path())?
                .prepare_query(self.embedder.as_ref())?;
        }
        Ok(manifest)
    }

    fn index_path_inner(&self, path: &Path) -> Result<GenerationManifest> {
        let operation = self.begin_mutation("index")?;
        self.ensure_mutation_allowed()?;
        if self.store.is_light() {
            return self.index_path_light(&operation, path);
        }
        let current = self.store.load_current()?;
        if let Some(generation) = &current {
            self.ensure_embedding_compatible(&generation.manifest)?;
        }
        let plan = self.plan_index(path)?;
        if plan.blocked {
            return Err(Error::Config(plan.reasons.join("; ")));
        }
        let confined =
            crate::corpus::CorpusPolicy::new(&self.project_root, &self.config)?.confine(path)?;
        let relative = confined
            .strip_prefix(&self.project_root)
            .map_err(|_| Error::PathOutsideRoot(confined.clone()))?
            .to_string_lossy()
            .replace('\\', "/");
        let prepared = indexer::prepare(&self.project_root, &self.config, &[confined])?;
        let mut files = Vec::new();
        let mut chunks = Vec::new();
        let mut embeddings = BTreeMap::new();
        let mut omissions = prepared.omissions;
        if let Some(current) = current {
            omissions.extend(
                current
                    .manifest
                    .omissions
                    .into_iter()
                    .filter(|item| !path_matches_scope(&item.path, &relative)),
            );
            let removed_ids = current
                .chunks
                .iter()
                .filter(|chunk| path_matches_scope(&chunk.file_path, &relative))
                .map(|chunk| chunk.id.clone())
                .collect::<HashSet<_>>();
            files.extend(
                current
                    .files
                    .into_iter()
                    .filter(|file| !path_matches_scope(&file.path, &relative)),
            );
            chunks.extend(
                current
                    .chunks
                    .into_iter()
                    .filter(|chunk| !removed_ids.contains(&chunk.id)),
            );
            embeddings.extend(
                current
                    .embeddings
                    .into_iter()
                    .filter(|(id, _)| !removed_ids.contains(id)),
            );
        }
        files.extend(prepared.files);
        chunks.extend(prepared.chunks);
        files.sort_by(|left, right| left.path.cmp(&right.path));
        chunks.sort_by(|left, right| {
            left.file_path
                .cmp(&right.file_path)
                .then_with(|| left.line_start.cmp(&right.line_start))
        });
        // A partial walk cannot restate the whole store's census; never carry stale counts.
        self.commit_with_omissions(&operation, files, chunks, embeddings, omissions, None)
    }

    /// Light store: read and embed only the scope, then swap its rows in one transaction.
    /// The rest of the corpus is neither loaded nor rewritten.
    fn index_path_light(
        &self,
        operation: &MutationOperation<'_>,
        path: &Path,
    ) -> Result<GenerationManifest> {
        let current = self.store.light_manifest()?;
        if let Some(manifest) = &current {
            self.ensure_embedding_compatible(manifest)?;
        }
        let plan = self.plan_index(path)?;
        if plan.blocked {
            return Err(Error::Config(plan.reasons.join("; ")));
        }
        let confined =
            crate::corpus::CorpusPolicy::new(&self.project_root, &self.config)?.confine(path)?;
        let relative = confined
            .strip_prefix(&self.project_root)
            .map_err(|_| Error::PathOutsideRoot(confined.clone()))?
            .to_string_lossy()
            .replace('\\', "/");
        let prepared = indexer::prepare(&self.project_root, &self.config, &[confined])?;
        let mut omissions = prepared.omissions;
        let reuse_ok = current.as_ref().is_some_and(|m| {
            m.embedding_reuse_identity.as_ref() == Some(&self.embedding_reuse_identity())
        });
        if let Some(manifest) = current {
            omissions.extend(
                manifest
                    .omissions
                    .into_iter()
                    .filter(|item| !path_matches_scope(&item.path, &relative)),
            );
        }
        let mut embeddings = if reuse_ok {
            crate::light_store::LightStore::open(&self.store.light_path())?
                .content_vectors(&prepared.chunks)?
        } else {
            BTreeMap::new()
        };
        self.embed_missing(operation, &prepared.chunks, &mut embeddings, &omissions)?;
        operation.begin_publication()?;
        let manifest = self.store.commit_light_delta(
            &relative,
            &prepared.files,
            &prepared.chunks,
            &embeddings,
            self.embedder.identity(),
            self.embedder.dimensions(),
            omissions,
            Some(self.embedding_reuse_identity()),
        )?;
        operation.finish(
            crate::types::JobState::Completed,
            Some(manifest.generation_id.clone()),
        );
        Ok(manifest)
    }

    /// Light store full build with checkpoints: every `indexing.checkpoint_files` files are
    /// embedded and committed atomically, so a stop or crash keeps them. A rerun reuses their
    /// stored vectors by chunk id (content identity) and embeds only what is missing.
    /// The last commit removes files that no longer exist and records omissions and census.
    fn sync_light(
        &self,
        operation: &MutationOperation<'_>,
        mut prepared: indexer::PreparedCorpus,
    ) -> Result<GenerationManifest> {
        // Keep the rule-by-rule census, but do not turn every rejected path into
        // resident query metadata. Full path explanations remain in `census`.
        if let Some(census) = &mut prepared.policy_census {
            census
                .explanations
                .retain(|_, decision| decision.admission != "never");
        }
        let meter = crate::store::CostMeter::start();
        let current = self.store.light_manifest()?;
        let reuse_ok = current.as_ref().is_some_and(|m| {
            self.ensure_embedding_compatible(m).is_ok()
                && m.embedding_reuse_identity.as_ref() == Some(&self.embedding_reuse_identity())
        });
        let existing_files = if reuse_ok {
            crate::light_store::LightStore::open(&self.store.light_path())?
                .files()?
                .into_iter()
                .map(|file| (file.path.clone(), file))
                .collect::<BTreeMap<_, _>>()
        } else {
            BTreeMap::new()
        };
        let identity = Some(self.embedding_reuse_identity());
        let commit = |scopes: &[&str],
                      files: &[crate::types::FileRecord],
                      chunks: &[crate::types::Chunk],
                      embeddings: &BTreeMap<String, Vec<f32>>,
                      omissions: Vec<crate::types::SourceOmission>,
                      census: Option<crate::policy_v2::PolicyCensus>| {
            self.store.commit_light_scopes(
                scopes,
                files,
                chunks,
                embeddings,
                self.embedder.identity(),
                self.embedder.dimensions(),
                omissions,
                identity.clone(),
                census,
            )
        };
        if current.is_some() && !reuse_ok {
            // Different model: nothing stored is reusable, and vectors must not mix.
            operation.check_cancelled()?;
            commit(&[""], &[], &[], &BTreeMap::new(), vec![], None)?;
        }
        let mut by_file: BTreeMap<&str, Vec<&crate::types::Chunk>> = BTreeMap::new();
        for chunk in &prepared.chunks {
            by_file
                .entry(chunk.file_path.as_str())
                .or_default()
                .push(chunk);
        }
        let (mut embedded, mut reused) = (0_u64, 0_u64);
        let step = self.config.indexing.checkpoint_files.max(1);
        let mut progress = crate::types::BuildProgress {
            committed_files: 0,
            planned_files: prepared.files.len() as u64,
        };
        self.store.mark_light_build(&progress)?;
        for batch in prepared.files.chunks(step) {
            let chunks = batch
                .iter()
                .flat_map(|f| {
                    by_file
                        .get(f.path.as_str())
                        .into_iter()
                        .flatten()
                        .map(|c| (*c).clone())
                })
                .collect::<Vec<_>>();
            let mut embeddings = if reuse_ok {
                crate::light_store::LightStore::open(&self.store.light_path())?
                    .content_vectors(&chunks)?
            } else {
                BTreeMap::new()
            };
            let had = embeddings.len() as u64;
            self.embed_missing(operation, &chunks, &mut embeddings, &prepared.omissions)?;
            reused += had;
            embedded += chunks.len() as u64 - had;
            if let Ok(mut evidence) = operation.evidence.lock() {
                *evidence = (prepared.omissions.clone(), embedded, reused);
            }
            operation.check_cancelled()?;
            // New files have nothing to delete. Unchanged complete checkpoints
            // need no replacement; validate exact stored vector IDs before reuse.
            let unchanged = reuse_ok
                && batch
                    .iter()
                    .all(|file| existing_files.get(&file.path) == Some(file))
                && crate::light_store::LightStore::open(&self.store.light_path())?
                    .vectors_for(&chunks.iter().map(|c| c.id.as_str()).collect::<Vec<_>>())?
                    .len()
                    == chunks.len();
            if !unchanged {
                let scopes = batch.iter().map(|f| f.path.as_str()).collect::<Vec<_>>();
                let checkpoint = commit(&scopes, batch, &chunks, &embeddings, vec![], None)?;
                self.store.record_cost(
                    checkpoint,
                    meter.finish(
                        embedded,
                        self.embedded_files.load(Ordering::Relaxed),
                        self.embedder.identity(),
                    ),
                )?;
            }
            progress.committed_files += batch.len() as u64;
            self.store.mark_light_build(&progress)?;
        }
        let live = prepared
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<HashSet<_>>();
        let stale = self.store.light_file_paths()?;
        let stale = stale
            .iter()
            .map(String::as_str)
            .filter(|p| !live.contains(p))
            .collect::<Vec<_>>();
        operation.begin_publication()?;
        let manifest = commit(
            &stale,
            &[],
            &[],
            &BTreeMap::new(),
            prepared.omissions,
            prepared.policy_census,
        )?;
        self.store.clear_light_build()?;
        operation.finish(
            crate::types::JobState::Completed,
            Some(manifest.generation_id.clone()),
        );
        Ok(manifest)
    }

    /// Recompute every embedding with the currently configured backend.
    pub fn reembed(&self) -> Result<GenerationManifest> {
        let operation = self.begin_mutation("reembed")?;
        self.ensure_mutation_allowed()?;
        let current = self.store.load_current()?.ok_or(Error::NotQueryable)?;
        self.commit_with_omissions(
            &operation,
            current.files,
            current.chunks,
            BTreeMap::new(),
            current.manifest.omissions,
            current.manifest.policy_census,
        )
    }

    pub fn query(&self, query: &str, options: QueryOptions) -> Result<ContextPack> {
        self.query_as(
            query,
            options,
            crate::query_stores::spoken_side(None).identity,
        )
    }
    /// An IPC request without native peer evidence cannot inherit the daemon owner's identity.
    /// This API can only narrow access; no caller-supplied role can promote it.
    pub fn query_unattributed(&self, query: &str, options: QueryOptions) -> Result<ContextPack> {
        self.query_as(
            query,
            options,
            crate::source_readers::CallerIdentity::Unknown,
        )
    }
    fn query_as(
        &self,
        query: &str,
        mut options: QueryOptions,
        identity: crate::source_readers::CallerIdentity,
    ) -> Result<ContextPack> {
        self.query_count.fetch_add(1, Ordering::Relaxed);
        if query.trim().is_empty() {
            return Err(Error::InvalidInput("query must not be empty".into()));
        }
        if options.limit == 0 {
            options.limit = 10;
        }
        let result = self.query_inner(query, &options, identity);
        if result.is_err() {
            self.error_count.fetch_add(1, Ordering::Relaxed);
        }
        result
    }

    fn query_inner(
        &self,
        query: &str,
        options: &QueryOptions,
        identity: crate::source_readers::CallerIdentity,
    ) -> Result<ContextPack> {
        if self.store.is_light() {
            let light = crate::light_store::LightStore::open_read_only(
                &self.store.light_path(),
                std::time::Instant::now() + std::time::Duration::from_secs(1),
            )?;
            if let Some(m) = light.query_manifest()? {
                self.ensure_embedding_compatible(&m)?;
            }
        }
        let mut generation = self
            .store
            .query_generation(query, identity)?
            .ok_or(Error::NotQueryable)?;
        self.append_words(query, &mut generation, identity)?;
        generation
            .chunks
            .retain(|chunk| crate::source_readers::chunk_allowed(identity, chunk));
        let allowed_ids: HashSet<_> = generation.chunks.iter().map(|c| c.id.clone()).collect();
        generation
            .embeddings
            .retain(|id, _| allowed_ids.contains(id));
        if generation.chunks.is_empty() {
            return Err(Error::NotQueryable);
        }
        self.ensure_embedding_compatible(&generation.manifest)?;
        let plan = planner::plan(query, options, &self.config);
        let filtered = generation
            .chunks
            .iter()
            .filter(|chunk| !options.exclude_chunk_ids.iter().any(|id| id == &chunk.id))
            .filter(|chunk| {
                !options
                    .exclude_paths
                    .iter()
                    .any(|path| path_matches_scope(&chunk.file_path, path))
            })
            .filter(|chunk| {
                (!options.code_only || chunk.chunk_type == crate::types::ChunkType::Code)
                    && (!options.docs_only || chunk.chunk_type != crate::types::ChunkType::Code)
            })
            .cloned()
            .collect::<Vec<_>>();
        let filtered_ids = filtered
            .iter()
            .map(|chunk| chunk.id.as_str())
            .collect::<HashSet<_>>();
        let filtered_embeddings = generation
            .embeddings
            .iter()
            .filter(|(id, _)| filtered_ids.contains(id.as_str()))
            .map(|(id, vector)| (id.clone(), vector.clone()))
            .collect::<BTreeMap<_, _>>();
        let suppression = authority::suppression_factors(&filtered, &self.config.authority)?;
        let mut retrieval_warnings = Vec::new();
        let semantic_hits = {
            match self
                .embedder
                .embed_batch_role(&[query.to_owned()], crate::embedder::EmbedRole::Query)
            {
                Ok(vectors)
                    if vectors.len() == 1
                        && vectors[0].len() == generation.manifest.embedding_dimensions
                        && vectors[0].iter().all(|v| v.is_finite()) =>
                {
                    select_plane(
                        semantic::search(&filtered_embeddings, &vectors[0], filtered.len()),
                        &suppression,
                        plan.semantic_budget,
                    )
                }
                Ok(_) => {
                    retrieval_warnings.push("semantic plane unavailable: invalid query vector count, dimensions or values".into());
                    Vec::new()
                }
                Err(error) => {
                    retrieval_warnings.push(format!("semantic plane unavailable: {error}"));
                    Vec::new()
                }
            }
        };
        let lexical_hits = select_plane(
            lexical::search(&filtered, query, plan.lexical_field, filtered.len()),
            &suppression,
            plan.lexical_budget,
        );
        let recency_hits = select_plane(
            recency::search(
                &filtered,
                now_unix_ms(),
                &self.config.retrieval,
                filtered.len(),
            ),
            &suppression,
            self.config.retrieval.max_candidates,
        );
        let mut authority_hits = authority::search(
            &filtered,
            &self.config.authority,
            self.config.retrieval.max_candidates,
        )?;
        let mut authority_hit_ids = authority_hits
            .iter()
            .map(|hit| hit.chunk_id.clone())
            .collect::<HashSet<_>>();
        for chunk in filtered
            .iter()
            .filter(|c| authority::has_intent_authority(c))
        {
            if authority_hit_ids.insert(chunk.id.clone()) {
                authority_hits.push(PlaneHit {
                    chunk_id: chunk.id.clone(),
                    score: 1.0,
                    reason: Some("required source-declared intent authority".into()),
                });
            }
        }
        for path in &plan.authority_guarantee_paths {
            for chunk in filtered
                .iter()
                .filter(|chunk| path_matches_scope(&chunk.file_path, path))
            {
                if authority_hit_ids.insert(chunk.id.clone()) {
                    authority_hits.push(PlaneHit {
                        chunk_id: chunk.id.clone(),
                        score: 1.5,
                        reason: Some(format!("required authority path `{path}`")),
                    });
                }
            }
        }
        authority_hits.sort_by(|left, right| right.score.total_cmp(&left.score));
        let structural_hits = select_plane(
            structural::search(&filtered, query, &options.boost_paths, filtered.len()),
            &suppression,
            plan.structural_budget,
        );
        let mut authority_ids = filtered
            .iter()
            .filter_map(|chunk| {
                authority::is_authority_path(&chunk.file_path, &self.config.authority)
                    .ok()
                    .filter(|value| *value)
                    .map(|_| chunk.id.clone())
            })
            .collect::<HashSet<_>>();
        for path in &plan.authority_guarantee_paths {
            authority_ids.extend(
                filtered
                    .iter()
                    .filter(|chunk| path_matches_scope(&chunk.file_path, path))
                    .map(|chunk| chunk.id.clone()),
            );
        }
        let mut candidates = fusion::fuse(
            &filtered,
            PlaneResults {
                lexical: &lexical_hits,
                semantic: &semantic_hits,
                recency: &recency_hits,
                authority: &authority_hits,
                structural: &structural_hits,
            },
            plan.intent,
            &authority_ids,
            filtered.len(),
        );
        let rerank = self.apply_rerank(
            query,
            &mut candidates,
            &semantic_hits,
            &mut retrieval_warnings,
        );
        let superseded = authority::superseded_ids(&generation.chunks);
        let mut pack = context::compile_with_supersession(
            &candidates,
            &plan,
            &self.config.retrieval,
            options.token_budget,
            options.limit,
            &superseded,
        );
        let model_status = self.embedder.status();
        let mut warnings = model_status.reasons.clone();
        warnings.extend(retrieval_warnings);
        for chunk in generation
            .chunks
            .iter()
            .filter(|c| superseded.contains(&c.id))
        {
            warnings.push(format!("source `{}` is superseded by admitted same-standing intent authority; exclusion does not reactivate it", chunk.id));
        }
        if plan.search_staging_first {
            warnings.push("change-local recall uses indexed file timestamps and structural scope; no staging/diff history is admitted".into());
        }
        warnings.push("token counts are character/4 estimates, not verified model-tokenizer counts; freshness is unknown".into());
        for path in &plan.authority_guarantee_paths {
            let available = filtered
                .iter()
                .any(|c| path_matches_scope(&c.file_path, path));
            let included = pack
                .authority_anchors
                .iter()
                .any(|a| path_matches_scope(&a.file_path, path));
            if !included {
                warnings.push(format!(
                    "required authority anchor `{path}` omitted: {}",
                    if available {
                        "budget, diversity, result limit or supersession; see omissions"
                    } else {
                        "absent from admitted scope or explicitly excluded"
                    }
                ));
            }
        }
        if plan.require_authority_anchors && pack.authority_anchors.is_empty() {
            warnings.push("required authority anchors unavailable in compiled context".into());
        }
        if plan.require_structural_traversal && structural_hits.is_empty() {
            warnings.push(
                "structural plane returned no candidates; relationship coverage is insufficient"
                    .into(),
            );
        }
        if generation
            .chunks
            .iter()
            .any(|chunk| chunk.source_reference.is_none())
        {
            warnings.push("one or more chunks have no verified native source reference; native lineage and intent standing are unverified".into());
        }
        if generation.chunks.iter().any(|c| {
            c.source_reference.as_ref().is_some_and(|r| {
                r.original_blake3.is_none()
                    || r.authority == crate::types::AuthorityStanding::Unknown
            })
        }) {
            warnings.push("one or more source references have unverified originals or unknown authority standing".into());
        }
        pack.receipt = Some(crate::types::ContextReceipt {
            schema_version: crate::types::STANDALONE_SCHEMA_VERSION,
            generation_id: generation.manifest.generation_id.clone(),
            source_digest: generation.manifest.source_digest.clone(),
            model_identity: generation.manifest.model_identity.clone(),
            embedding_dimensions: generation.manifest.embedding_dimensions,
            config_blake3: blake3::hash(&serde_json::to_vec(&self.config)?)
                .to_hex()
                .to_string(),
            query_blake3: blake3::hash(query.as_bytes()).to_hex().to_string(),
            query_options: options.clone(),
            plan,
            model_status,
            rerank: Some(rerank),
            warnings,
        });
        Ok(pack)
    }

    #[must_use]
    pub fn query_plan(&self, query: &str, options: &QueryOptions) -> QueryPlan {
        planner::plan(query, options, &self.config)
    }

    pub fn status(&self) -> Result<StatusInfo> {
        let mut status = self.store.status()?;
        let active_job = self
            .active_job
            .lock()
            .map_err(|_| Error::Storage("active job state was poisoned".into()))?
            .as_ref()
            .map(|job| job.operation.clone());
        if active_job.is_some() {
            if status.build.is_none() {
                status.pipeline_status = "busy".into();
            }
            status.active_job = active_job;
        }
        Ok(status)
    }

    /// Observe the actual unique job identity without requesting cancellation.
    /// A Running receipt can mean cancellation requested or publication started;
    /// its reasons distinguish those phases. Terminal outcome comes from the worker.
    pub fn active_job_receipt(&self) -> Result<Option<crate::types::JobReceipt>> {
        let active = self
            .active_job
            .lock()
            .map_err(|_| Error::Storage("active job state was poisoned".into()))?;
        Ok(active.as_ref().map(ActiveJob::receipt))
    }

    /// Observe the last completed process-local job without starting any work.
    pub fn recent_job_receipt(&self) -> Result<Option<crate::types::JobReceipt>> {
        Ok(self
            .recent_job
            .lock()
            .map_err(|_| Error::Storage("recent job state was poisoned".into()))?
            .clone())
    }

    /// Observe an active or the single most recently finished process-local job.
    /// No persisted history: unknown, evicted, or restart-lost IDs are refused.
    pub fn job_receipt(&self, job_id: &str) -> Result<crate::types::JobReceipt> {
        let active = self
            .active_job
            .lock()
            .map_err(|_| Error::Storage("active job state was poisoned".into()))?;
        if let Some(job) = active.as_ref().filter(|job| job.id == job_id) {
            return Ok(job.receipt());
        }
        let recent = self
            .recent_job
            .lock()
            .map_err(|_| Error::Storage("recent job state was poisoned".into()))?;
        recent
            .as_ref()
            .filter(|job| job.job_id == job_id)
            .cloned()
            .ok_or_else(|| Error::InvalidInput("unknown or evicted job ID".into()))
    }

    /// Accept cooperative cancellation only before the synchronized publication gate.
    /// Success acknowledges a request, not completion: the job remains Running until
    /// its operation returns JobCancelled. An in-flight backend must return first.
    pub fn cancel_job(&self, job_id: &str) -> Result<crate::types::JobReceipt> {
        let active = self
            .active_job
            .lock()
            .map_err(|_| Error::Storage("active job state was poisoned".into()))?;
        let job = active
            .as_ref()
            .filter(|job| job.id == job_id)
            .ok_or_else(|| Error::InvalidInput("unknown or completed job ID".into()))?;
        if !matches!(job.operation.as_str(), "sync" | "index" | "reembed") {
            return Err(Error::UnsupportedCapability(
                "cancellation of this operation".into(),
            ));
        }
        if job.publishing {
            return Err(Error::InvalidInput(
                "publication already started; cancellation refused".into(),
            ));
        }
        job.cancelled.store(true, Ordering::Release);
        Ok(job.receipt())
    }

    fn rerank_observation(&self) -> crate::types::RerankStatus {
        crate::reranker::Reranker::status_for(&self.config.rerank, self.reranker.as_ref())
    }

    /// Rescore a recall-oriented pool with the reranker: the top-`depth` fused candidates plus the
    /// top-`depth` semantic hits (a relevant passage that only the semantic plane finds must still
    /// reach the reranker). The pool keeps its own set of fused scores, assigned in reranked
    /// order, so non-pool candidates are not disturbed. Failure leaves the fused order and is
    /// reported as `degraded` in the receipt.
    fn apply_rerank(
        &self,
        query: &str,
        candidates: &mut [fusion::RankedCandidate],
        semantic_hits: &[PlaneHit],
        warnings: &mut Vec<String>,
    ) -> crate::types::RerankStatus {
        use crate::types::RerankState;
        let mut status = self.rerank_observation();
        let Some(reranker) = &self.reranker else {
            return status;
        };
        candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
        let depth = reranker.depth();
        let mut semantic = semantic_hits.iter().collect::<Vec<_>>();
        semantic.sort_by(|a, b| b.score.total_cmp(&a.score));
        let semantic_ids = semantic
            .iter()
            .take(depth)
            .map(|hit| hit.chunk_id.as_str())
            .collect::<HashSet<_>>();
        let pool = candidates
            .iter()
            .enumerate()
            .filter(|(i, c)| *i < depth || semantic_ids.contains(c.chunk.id.as_str()))
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        let n = pool.len();
        let documents = pool
            .iter()
            .map(|&i| candidates[i].chunk.content.clone())
            .collect::<Vec<_>>();
        match reranker.score(query, &documents) {
            Ok(scores) => {
                // `pool` is ascending by position, i.e. descending fused score.
                let slots = pool
                    .iter()
                    .map(|&i| candidates[i].score)
                    .collect::<Vec<_>>();
                let mut order = (0..n).collect::<Vec<_>>();
                order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]).then(a.cmp(&b)));
                let originals = pool
                    .iter()
                    .map(|&i| candidates[i].clone())
                    .collect::<Vec<_>>();
                for (slot, &k) in order.iter().enumerate() {
                    let mut c = originals[k].clone();
                    c.score = slots[slot];
                    c.provenance.planes.push("rerank".into());
                    c.provenance.scores.push(scores[k]);
                    candidates[pool[slot]] = c;
                }
                status.state = RerankState::Active;
                status.scored = n;
                status.reasons = vec![format!(
                    "reranked {n} candidates (top {depth} fused plus top {depth} semantic)"
                )];
            }
            Err(error) => {
                status.state = RerankState::Degraded;
                status.reasons = vec![format!("rerank unavailable; fused order kept: {error}")];
                warnings.push(status.reasons[0].clone());
            }
        }
        status
    }

    pub fn health(&self) -> Result<HealthInfo> {
        let status = self.status()?;
        Ok(HealthInfo {
            daemon_identity: format!("lorengd/{}", env!("CARGO_PKG_VERSION")),
            endpoint: self
                .config
                .socket_path(&self.project_root)
                .display()
                .to_string(),
            uptime_seconds: ((now_unix_ms() - self.started_at_unix_ms).max(0) / 1_000) as u64,
            query_count: self.query_count.load(Ordering::Relaxed),
            error_count: self.error_count.load(Ordering::Relaxed),
            pipeline_status: status.pipeline_status,
            embedding_backend: self.embedder.identity(),
            model_status: Some(self.embedder.status()),
            rerank_status: Some(self.rerank_observation()),
        })
    }

    pub fn generation_ids(&self) -> Result<Vec<String>> {
        self.store.generation_ids()
    }

    pub fn generation_info(&self) -> Result<Option<crate::store::GenerationManifest>> {
        Ok(self
            .store
            .load_current()?
            .map(|generation| generation.manifest))
    }

    pub fn list_indexed(&self) -> Result<Vec<crate::types::FileRecord>> {
        Ok(self
            .store
            .load_current()?
            .map_or_else(Vec::new, |generation| generation.files))
    }

    pub fn prune_generations(&self) -> Result<Vec<String>> {
        let operation = self.begin_mutation("prune")?;
        self.ensure_mutation_allowed()?;
        let removed = self.store.prune(
            self.config.maintenance.retain_generations,
            self.config.maintenance.retain_younger_than_seconds,
            &self.config.maintenance.protect_generations,
            self.config.maintenance.include_invalid_generations,
        )?;
        operation.finish(crate::types::JobState::Completed, None);
        Ok(removed)
    }

    // Preserve the existing internal commit seam used by cancellation tests.
    #[cfg(test)]
    fn commit(
        &self,
        operation: &MutationOperation<'_>,
        files: Vec<crate::types::FileRecord>,
        chunks: Vec<crate::types::Chunk>,
        embeddings: BTreeMap<String, Vec<f32>>,
    ) -> Result<GenerationManifest> {
        self.commit_with_omissions(operation, files, chunks, embeddings, vec![], None)
    }

    fn commit_with_omissions(
        &self,
        operation: &MutationOperation<'_>,
        files: Vec<crate::types::FileRecord>,
        chunks: Vec<crate::types::Chunk>,
        mut embeddings: BTreeMap<String, Vec<f32>>,
        omissions: Vec<crate::types::SourceOmission>,
        policy_census: Option<crate::policy_v2::PolicyCensus>,
    ) -> Result<GenerationManifest> {
        self.embed_missing(operation, &chunks, &mut embeddings, &omissions)?;
        operation.begin_publication()?;
        let manifest = self.store.commit_with_census(
            files,
            chunks,
            embeddings,
            self.embedder.identity(),
            self.embedder.dimensions(),
            omissions,
            Some(self.embedding_reuse_identity()),
            policy_census,
        )?;
        if self.store.is_light() {
            crate::light_store::LightStore::open(&self.store.light_path())?
                .prepare_query(self.embedder.as_ref())?;
        }
        operation.finish(
            crate::types::JobState::Completed,
            Some(manifest.generation_id.clone()),
        );
        Ok(manifest)
    }

    /// Embed the chunks without a reusable vector and drop vectors no chunk owns.
    fn embed_missing(
        &self,
        operation: &MutationOperation<'_>,
        chunks: &[crate::types::Chunk],
        embeddings: &mut BTreeMap<String, Vec<f32>>,
        omissions: &[crate::types::SourceOmission],
    ) -> Result<()> {
        operation.check_cancelled()?;
        let missing = chunks
            .iter()
            .filter(|chunk| !embeddings.contains_key(&chunk.id))
            .collect::<Vec<_>>();
        self.embedded_files.fetch_add(
            missing
                .iter()
                .map(|c| c.file_path.as_str())
                .collect::<HashSet<_>>()
                .len() as u64,
            Ordering::Relaxed,
        );
        let embedded = missing.len() as u64;
        let reused = chunks.len() as u64 - embedded;
        if let Ok(mut evidence) = operation.evidence.lock() {
            *evidence = (omissions.to_vec(), 0, reused);
        }
        for batch in missing.chunks(self.config.embedding.batch_size.max(1)) {
            operation.check_cancelled()?;
            let texts = batch
                .iter()
                .map(|chunk| chunk.content.clone())
                .collect::<Vec<_>>();
            let result = self.embedder.embed_batch(&texts);
            operation.check_cancelled()?;
            let vectors = result?;
            if vectors.len() != batch.len() {
                return Err(Error::Embedding("embedding batch count mismatch".into()));
            }
            if let Ok(mut evidence) = operation.evidence.lock() {
                evidence.1 += batch.len() as u64;
            }
            for (chunk, vector) in batch.iter().zip(vectors) {
                embeddings.insert(chunk.id.clone(), vector);
            }
        }
        let known = chunks
            .iter()
            .map(|chunk| chunk.id.as_str())
            .collect::<HashSet<_>>();
        embeddings.retain(|id, _| known.contains(id.as_str()));
        Ok(())
    }

    fn embedding_reuse_identity(&self) -> crate::types::EmbeddingReuseIdentity {
        crate::types::EmbeddingReuseIdentity {
            model_id: self.config.embedding.model_id.clone(),
            command_blake3: self.config.embedding.command_blake3.clone(),
            model_blake3: self.config.embedding.model_blake3.clone(),
            preprocessing_identity: self.embedder.status().preprocessing_identity,
            configured_preprocessing_identity: self.config.embedding.preprocessing_identity.clone(),
        }
    }

    fn ensure_embedding_compatible(&self, manifest: &GenerationManifest) -> Result<()> {
        if manifest.model_identity != self.embedder.identity()
            || manifest.embedding_dimensions != self.embedder.dimensions()
        {
            return Err(Error::Embedding(format!(
                "generation embedding identity/dimensions ({}, {}) differ from selected backend ({}, {}); deliberate reembed required before query or incremental reuse",
                manifest.model_identity, manifest.embedding_dimensions,
                self.embedder.identity(), self.embedder.dimensions()
            )));
        }
        Ok(())
    }

    fn begin_mutation(&self, name: &str) -> Result<MutationOperation<'_>> {
        let guard = self
            .mutation_guard
            .try_lock()
            .map_err(|error| match error {
                TryLockError::WouldBlock => Error::MutationBusy,
                TryLockError::Poisoned(_) => {
                    Error::Storage("process mutation guard was poisoned".into())
                }
            })?;
        let mut active = self
            .active_job
            .lock()
            .map_err(|_| Error::Storage("active job state was poisoned".into()))?;
        self.embedded_files.store(0, Ordering::Relaxed);
        let job_id = uuid::Uuid::new_v4().to_string();
        let cancelled = Arc::new(AtomicBool::new(false));
        *active = Some(ActiveJob {
            id: job_id.clone(),
            operation: name.to_owned(),
            cancelled: Arc::clone(&cancelled),
            publishing: false,
        });
        drop(active);
        Ok(MutationOperation {
            _guard: guard,
            active_job: &self.active_job,
            recent_job: &self.recent_job,
            outcome: Mutex::new(None),
            evidence: Mutex::new((vec![], 0, 0)),
            job_id,
            cancelled,
        })
    }

    fn ensure_mutation_allowed(&self) -> Result<()> {
        let state = service_state::read(&self.project_root)?;
        if state.locked {
            return Err(Error::LockedOff(state.reason));
        }
        Ok(())
    }
}

struct ActiveJob {
    id: String,
    operation: String,
    cancelled: Arc<AtomicBool>,
    publishing: bool,
}

impl ActiveJob {
    fn receipt(&self) -> crate::types::JobReceipt {
        crate::types::JobReceipt {
            omissions: vec![],
            embedded: 0,
            reused: 0,
            schema_version: crate::types::STANDALONE_SCHEMA_VERSION,
            job_id: self.id.clone(),
            operation: self.operation.clone(),
            state: crate::types::JobState::Running,
            generation_id: None,
            reasons: if self.publishing {
                vec!["publication started; cancellation is no longer accepted".into()]
            } else if self.cancelled.load(Ordering::Acquire) {
                vec!["cancellation requested; awaiting cooperative checkpoint".into()]
            } else {
                Vec::new()
            },
        }
    }
}

struct MutationOperation<'a> {
    _guard: MutexGuard<'a, ()>,
    active_job: &'a Mutex<Option<ActiveJob>>,
    recent_job: &'a Mutex<Option<crate::types::JobReceipt>>,
    outcome: Mutex<Option<(crate::types::JobState, Option<String>)>>,
    evidence: Mutex<(Vec<crate::types::SourceOmission>, u64, u64)>,
    job_id: String,
    cancelled: Arc<AtomicBool>,
}

impl MutationOperation<'_> {
    fn finish(&self, state: crate::types::JobState, generation: Option<String>) {
        if let Ok(mut outcome) = self.outcome.lock() {
            *outcome = Some((state, generation));
        }
    }

    fn check_cancelled(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            self.finish(crate::types::JobState::Cancelled, None);
            return Err(Error::JobCancelled(self.job_id.clone()));
        }
        Ok(())
    }

    /// Cancellation acceptance and publication linearize under this same mutex.
    /// No store staging or pointer writes occur before this gate succeeds.
    fn begin_publication(&self) -> Result<()> {
        let mut active = self
            .active_job
            .lock()
            .map_err(|_| Error::Storage("active job state was poisoned".into()))?;
        let job = active
            .as_mut()
            .filter(|job| job.id == self.job_id)
            .ok_or_else(|| {
                Error::Storage("mutation job identity lost before publication".into())
            })?;
        self.check_cancelled()?;
        if job.publishing {
            return Err(Error::Storage("publication gate entered twice".into()));
        }
        job.publishing = true;
        Ok(())
    }
}

impl Drop for MutationOperation<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.active_job.lock() {
            if active.as_ref().is_some_and(|job| job.id == self.job_id) {
                let mut receipt = active.as_ref().unwrap().receipt();
                let outcome = self.outcome.lock().ok().and_then(|mut value| value.take());
                let (state, generation) =
                    outcome.unwrap_or((crate::types::JobState::Interrupted, None));
                if let Ok(evidence) = self.evidence.lock() {
                    receipt.omissions = evidence.0.clone();
                    receipt.embedded = evidence.1;
                    receipt.reused = evidence.2;
                }
                receipt.state = state;
                receipt.generation_id = generation;
                receipt.reasons = if receipt.state == crate::types::JobState::Interrupted {
                    vec!["operation ended without a certified completion or cancellation; inspect original result".into()]
                } else {
                    Vec::new()
                };
                if let Ok(mut recent) = self.recent_job.lock() {
                    *recent = Some(receipt);
                }
                *active = None;
            }
        }
    }
}

fn path_matches_scope(path: &str, scope: &str) -> bool {
    let normalized = scope.trim_start_matches("./").trim_end_matches('/');
    normalized.is_empty()
        || path == normalized
        || path
            .strip_prefix(normalized)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or_default()
}

fn select_plane(
    mut hits: Vec<PlaneHit>,
    suppression: &std::collections::HashMap<String, f32>,
    limit: usize,
) -> Vec<PlaneHit> {
    for hit in &mut hits {
        if let Some(factor) = suppression.get(&hit.chunk_id) {
            hit.score *= factor;
            let reason = hit.reason.get_or_insert_with(String::new);
            reason.push_str(&format!(
                "; authority suppression before selection: {factor}"
            ));
        }
    }
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.chunk_id.cmp(&b.chunk_id))
    });
    hits.truncate(limit);
    hits
}

#[cfg(test)]
#[path = "../tests/T01/cancellation_v2.rs"]
mod cancellation_v2_tests;

#[cfg(test)]
#[path = "../tests/T04/job_observation_reconciliation.rs"]
mod job_observation_reconciliation_tests;
