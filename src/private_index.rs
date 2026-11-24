//! Checkpoint-local private and agent views of admitted native readers.
use super::*;
use crate::types::{Chunk, FileRecord};
use crate::{
    error::IoContext, light_store::LightStore, source_readers as readers, store::CostMeter,
};

struct WordSource {
    root: readers::SourceRoot,
    matcher: globset::GlobMatcher,
}
impl Engine {
    /// Store selectors for trusted hook settings. Both are beside the working store.
    /// Where the private side's two stores are named: the configured private folder, else beside
    /// the working store. Whether they are read or written at all is `private_stores`.
    pub fn words_store_paths(&self) -> (PathBuf, PathBuf) {
        let base = self.store.light_path();
        let directory = self
            .config
            .indexing
            .words_root
            .as_deref()
            .unwrap_or_else(|| base.parent().expect("store has parent"));
        (
            directory.join("private.sqlite"),
            directory.join("agent.sqlite"),
        )
    }

    /// The home his words are read from: the configured state home, else the configured namespace
    /// root, else the folder of a namespace manifest named in the settings or the environment.
    /// None when nothing is configured: the built-in manifest's real home is never a fallback.
    fn data_home(&self) -> Option<PathBuf> {
        let indexing = &self.config.indexing;
        indexing
            .state_root
            .clone()
            .or_else(|| indexing.policy_v2_namespace_root.clone())
            .or_else(|| {
                indexing
                    .namespace_manifest
                    .clone()
                    .or_else(|| std::env::var_os("LORENGINE_NAMESPACE_MANIFEST").map(PathBuf::from))
                    .and_then(|m| m.parent().map(Path::to_path_buf))
            })
    }

    /// The private side's two stores when a private side is configured: a private folder named in
    /// the settings, or a self-contained tree with no state home of its own (a namespace root or
    /// manifest naming it). A relocated state home without a private folder, or nothing
    /// configured, has none: no private reader runs and nothing private is written.
    pub fn private_stores(&self) -> Option<(PathBuf, PathBuf)> {
        let indexing = &self.config.indexing;
        let contained = indexing.state_root.is_none()
            && (indexing.policy_v2_namespace_root.is_some()
                || indexing.namespace_manifest.is_some()
                || std::env::var_os("LORENGINE_NAMESPACE_MANIFEST").is_some());
        (indexing.words_root.is_some() || contained).then(|| self.words_store_paths())
    }

    pub(super) fn append_words(
        &self,
        query: &str,
        generation: &mut crate::store::Generation,
        identity: readers::CallerIdentity,
    ) -> Result<()> {
        if !self.config.indexing.policy_v2 {
            return Ok(());
        }
        // The query core resolves its caller once, before any store is chosen.
        let Some((private, agent)) = self.private_stores() else {
            return Ok(());
        };
        let path = if identity == readers::CallerIdentity::Own {
            private
        } else {
            agent
        };
        if !path.exists() {
            return Ok(());
        }
        let light = LightStore::open_read_only(
            &path,
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        )?
        .for_caller(identity);
        let Some(manifest) = light.query_manifest()? else {
            return Ok(());
        };
        if manifest.model_identity != generation.manifest.model_identity {
            return Err(Error::NotQueryable);
        }
        let lexical = light.search(&crate::prepared_query::lexical_query(query), 64)?;
        let mut ids = lexical.iter().cloned().collect::<HashSet<_>>();
        ids.extend(
            light
                .dense_query(
                    query,
                    std::time::Instant::now() + std::time::Duration::from_millis(500),
                    &manifest.generation_id,
                )?
                .into_iter()
                .map(|h| h.chunk_id),
        );
        for id in ids {
            if let Some(mut c) = light.chunk(&id)? {
                if identity != readers::CallerIdentity::Own
                    && !matches!(
                        c.metadata.get("layer").map(String::as_str),
                        Some("typed" | "ledger")
                    )
                {
                    continue;
                }
                if let Some(v) = light.vector(&id)? {
                    if let Some(rank) = lexical.iter().position(|candidate| candidate == &id) {
                        c.metadata
                            .insert("_query_native_rank".into(), rank.to_string());
                    }
                    generation.embeddings.insert(id, v);
                    generation.chunks.push(c);
                }
            }
        }
        Ok(())
    }

    fn words_roots(&self) -> Result<Vec<WordSource>> {
        if !self.config.indexing.policy_v2 {
            return Ok(Vec::new());
        }
        let policy = match &self.config.indexing.policy_file {
            Some(path) => crate::policy_v2::CompiledPolicy::load(path)?,
            None => {
                crate::policy_v2::CompiledPolicy::parse(include_str!("../policy/policy-v3.toml"))?
            }
        };
        // His words are read from the configured data home, never from the real home behind it.
        let Some(base) = self.data_home() else {
            return Ok(Vec::new());
        };
        let manifest =
            crate::policy_v2::manifest_path(self.config.indexing.namespace_manifest.as_deref());
        let roots = crate::policy_v2::load_roots(&manifest)?;
        let mut result = Vec::new();
        for source in &policy.policy.private_source {
            let (scope, pattern) = if source.place.starts_with("root:") {
                source
                    .place
                    .split_once('/')
                    .ok_or_else(|| Error::Config("private source role requires path".into()))?
            } else {
                source
                    .place
                    .split_once(':')
                    .ok_or_else(|| Error::Config("private source requires place".into()))?
            };
            let mut prefix = pattern
                .split('/')
                .take_while(|part| !part.contains(['*', '?', '[', '{']))
                .collect::<PathBuf>();
            if prefix.extension().is_some() {
                prefix.pop();
            }
            let source_base = if let Some(role) = scope.strip_prefix("root:") {
                let Some(dir) = roots.roles.get(role) else {
                    continue;
                };
                base.join(dir)
            } else if scope == "home" {
                base.to_path_buf()
            } else {
                return Err(Error::Config(
                    "private source requires home or root role".into(),
                ));
            };
            let path = source_base.join(prefix);
            let matcher = globset::GlobBuilder::new(&source_base.join(pattern).to_string_lossy())
                .literal_separator(true)
                .build()
                .map_err(|e| Error::Config(format!("private source glob: {e}")))?
                .compile_matcher();
            let kind = match source.kind.as_str() {
                "claude" => readers::Kind::Claude,
                "codex" => readers::Kind::Codex,
                "opencode" => readers::Kind::Opencode,
                "chatgpt" => readers::Kind::Chatgpt,
                "voxtype" => readers::Kind::Voxtype,
                "corrected_voice" => readers::Kind::CorrectedVoice,
                "voice_ledger" => readers::Kind::VoiceLedger,
                _ => return Err(Error::Config("unknown private reader".into())),
            };
            let path = if kind == readers::Kind::Opencode && path.is_dir() {
                path.join("opencode.db")
            } else {
                path
            };
            if path.components().any(|p| p.as_os_str() == "ovrin-private") {
                return Err(Error::Config("private storage cannot be a source".into()));
            }
            result.push(WordSource {
                root: readers::SourceRoot { kind, path },
                matcher,
            });
        }
        Ok(result)
    }

    pub(super) fn sync_words(&self, template: &GenerationManifest) -> Result<()> {
        let Some((private_path, agent_path)) = self.private_stores() else {
            LightStore::open(&self.store.light_path())?.prepare_query(self.embedder.as_ref())?;
            return Ok(());
        };
        let sources = self.words_roots()?;
        let mut roots = Vec::new();
        for source in &sources {
            if !roots.iter().any(|root: &readers::SourceRoot| {
                root.kind == source.root.kind && root.path == source.root.path
            }) {
                roots.push(source.root.clone());
            }
        }
        if !self.config.indexing.policy_v2 {
            LightStore::open(&self.store.light_path())?.prepare_query(self.embedder.as_ref())?;
            return Ok(());
        }
        let meter = CostMeter::start();
        let inventory = readers::source_files(&roots, |root, path| {
            sources
                .iter()
                .any(|source| source.root.kind == root.kind && source.matcher.is_match(path))
        });
        let mut fingerprints = BTreeMap::new();
        use std::os::unix::fs::MetadataExt;
        for source in &inventory {
            let m = std::fs::metadata(&source.path).at(&source.path)?;
            let mut stamp = format!(
                "reader-v{}:{:?}:{}:{}:{}:{}:{}",
                readers::READER_VERSION,
                source.kind,
                m.len(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec()
            );
            if source.kind == readers::Kind::Opencode {
                let wal = PathBuf::from(format!("{}-wal", source.path.display()));
                if let Ok(m) = std::fs::metadata(wal) {
                    stamp.push_str(&format!(":{}:{}:{}", m.len(), m.mtime(), m.mtime_nsec()));
                }
            }
            if source.kind == readers::Kind::CorrectedVoice {
                let receipt = source.path.with_file_name("corrections.json");
                if let Ok(m) = std::fs::metadata(receipt) {
                    stamp.push_str(&format!(
                        ":{}:{}:{}:{}:{}",
                        m.len(),
                        m.mtime(),
                        m.mtime_nsec(),
                        m.ctime(),
                        m.ctime_nsec()
                    ));
                }
            }
            fingerprints.insert(source.path.to_string_lossy().into_owned(), stamp);
        }
        let mut changed = HashSet::new();
        let mut bootstrap = false;
        for path in [&private_path, &agent_path] {
            crate::store::ensure_private_dir(path.parent().expect("store parent"))?;
            let store = LightStore::open(path)?;
            store.connection.execute_batch("CREATE TABLE IF NOT EXISTS native_sources(path TEXT PRIMARY KEY,stamp TEXT NOT NULL); CREATE TABLE IF NOT EXISTS native_records(source TEXT NOT NULL,path TEXT PRIMARY KEY,session TEXT NOT NULL,kind TEXT NOT NULL); CREATE INDEX IF NOT EXISTS native_records_source ON native_records(source); CREATE INDEX IF NOT EXISTS native_records_session ON native_records(session);").map_err(|e|Error::Storage(e.to_string()))?;
            let old = store.manifest()?;
            if !old
                .as_ref()
                .is_some_and(|m| m.embedding_reuse_identity == template.embedding_reuse_identity)
            {
                bootstrap = true;
            }
            let mut st = store
                .connection
                .prepare("SELECT path,stamp FROM native_sources")
                .map_err(|e| Error::Storage(e.to_string()))?;
            let rows = st
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(|e| Error::Storage(e.to_string()))?;
            let entries = rows
                .collect::<std::result::Result<BTreeMap<_, _>, _>>()
                .map_err(|e| Error::Storage(e.to_string()))?;
            if entries.is_empty() {
                bootstrap = true;
            }
            for (name, stamp) in &fingerprints {
                if entries.get(name) != Some(stamp) {
                    changed.insert(name.clone());
                }
            }
            for name in entries.keys() {
                if !fingerprints.contains_key(name) {
                    changed.insert(name.clone());
                }
            }
        }
        if bootstrap {
            changed.extend(fingerprints.keys().cloned());
        }
        if changed.is_empty() && !bootstrap {
            for path in [&private_path, &agent_path] {
                LightStore::open(path)?.prepare_query(self.embedder.as_ref())?;
            }
            LightStore::open(&self.store.light_path())?.prepare_query(self.embedder.as_ref())?;
            return Ok(());
        }
        // Corrections and originals share recording authority. Expand only recording
        // peers already identified by the readers, never unrelated native sessions.
        let store = LightStore::open(&private_path)?;
        let mut related = Vec::new();
        for source in &changed {
            let mut st=store.connection.prepare("SELECT DISTINCT b.source FROM native_records b WHERE b.session IN (SELECT DISTINCT a.session FROM native_records a WHERE a.source=?1 AND a.kind IN ('Voxtype','CorrectedVoice'))").map_err(|e|Error::Storage(e.to_string()))?;
            for path in st
                .query_map([source], |r| r.get::<_, String>(0))
                .map_err(|e| Error::Storage(e.to_string()))?
            {
                related.push(path.map_err(|e| Error::Storage(e.to_string()))?);
            }
        }
        changed.extend(related);
        let mut sessions = HashSet::new();
        let mut peers = BTreeMap::<String, Vec<String>>::new();
        for source in &inventory {
            let session = if source.kind == readers::Kind::Voxtype {
                Some(format!(
                    "voxtype:{}",
                    source.path.parent().unwrap_or(&source.path).display()
                ))
            } else if source.kind == readers::Kind::CorrectedVoice {
                let receipt = source.path.with_file_name("corrections.json");
                std::fs::metadata(&receipt)
                    .ok()
                    .filter(|m| m.len() <= 16 * 1024 * 1024)
                    .and_then(|_| std::fs::read(receipt).ok())
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    .and_then(|v| {
                        if v["source"]["kind"] == "voxtype" {
                            v["source"]["path"]
                                .as_str()
                                .and_then(|p| Path::new(p).parent())
                                .map(|p| format!("voxtype:{}", p.display()))
                        } else {
                            None
                        }
                    })
            } else {
                None
            };
            if let Some(session) = session {
                let name = source.path.to_string_lossy().into_owned();
                if changed.contains(&name) {
                    sessions.insert(session.clone());
                }
                peers.entry(session).or_default().push(name);
            }
        }
        // A deleted correction is still represented in the previous source map.
        for source in &changed {
            let mut st=store.connection.prepare("SELECT DISTINCT session FROM native_records WHERE source=?1 AND kind IN ('Voxtype','CorrectedVoice')").map_err(|e|Error::Storage(e.to_string()))?;
            for session in st
                .query_map([source], |r| r.get::<_, String>(0))
                .map_err(|e| Error::Storage(e.to_string()))?
            {
                sessions.insert(session.map_err(|e| Error::Storage(e.to_string()))?);
            }
        }
        for session in sessions {
            if let Some(paths) = peers.get(&session) {
                changed.extend(paths.iter().cloned());
            }
        }
        let mut mappings = BTreeMap::new();
        let mut digests = BTreeMap::<String, String>::new();
        let mut private = BTreeMap::new();
        let mut agent = BTreeMap::new();
        let census = readers::read_sources_selected(
            &roots,
            |root, path| {
                changed.contains(&path.to_string_lossy().into_owned())
                    && sources.iter().any(|source| {
                        source.root.kind == root.kind && source.matcher.is_match(path)
                    })
            },
            |record| {
                let mut chunk = readers::to_index_chunk(&record);
                let source = record
                    .locator
                    .split(":line:")
                    .next()
                    .unwrap_or(&record.locator)
                    .split("#/")
                    .next()
                    .unwrap_or(&record.locator)
                    .to_owned();
                if !digests.contains_key(&source) {
                    if let Ok(mut file) = std::fs::File::open(&source) {
                        use std::io::Read;
                        let mut hasher = blake3::Hasher::new();
                        let mut buffer = [0_u8; 65536];
                        while let Ok(n) = file.read(&mut buffer) {
                            if n == 0 {
                                digests
                                    .insert(source.clone(), hasher.finalize().to_hex().to_string());
                                break;
                            }
                            hasher.update(&buffer[..n]);
                        }
                    }
                }
                if let Some(digest) = digests.get(&source) {
                    use crate::types::*;
                    let segment = record
                        .segment_id
                        .strip_prefix("segment:")
                        .and_then(|s| s.split(':').next())
                        .and_then(|s| s.parse::<u32>().ok());
                    let line = record
                        .locator
                        .rsplit_once(":line:")
                        .and_then(|(_, n)| n.parse::<u32>().ok());
                    let mut annotations = BTreeMap::new();
                    if let Some(n) = segment {
                        annotations.insert(
                            if record.kind == readers::Kind::Voxtype {
                                "admitted_json_pointer"
                            } else {
                                "native_json_pointer"
                            }
                            .into(),
                            format!("/segments/{n}"),
                        );
                    }
                    chunk.source_reference = Some(SourceReference {
                        schema_version: STANDALONE_SCHEMA_VERSION,
                        source_id: record.source_id.clone(),
                        source_kind: if chunk.chunk_type == ChunkType::Voice {
                            SourceKind::Voxtype
                        } else if record.kind == readers::Kind::VoiceLedger {
                            SourceKind::Document
                        } else {
                            SourceKind::NativeChat
                        },
                        admitted_path: source.clone(),
                        admitted_blake3: digest.clone(),
                        original_path: None,
                        original_blake3: None,
                        locator: SourceLocator {
                            line_start: line,
                            line_end: line,
                            session_id: Some(record.session_id.clone()),
                            turn_id: Some(record.segment_id.clone()),
                            segment_id: segment,
                            ..Default::default()
                        },
                        standing: if matches!(
                            record.kind,
                            readers::Kind::CorrectedVoice | readers::Kind::VoiceLedger
                        ) {
                            SourceStanding::Derived
                        } else {
                            SourceStanding::Original
                        },
                        // Speaker attribution does not by itself declare intent standing.
                        authority: AuthorityStanding::Unknown,
                        supersedes: vec![],
                        annotations,
                    });
                }
                mappings.insert(
                    chunk.file_path.clone(),
                    (
                        source,
                        record.session_id.clone(),
                        format!("{:?}", record.kind),
                    ),
                );
                if matches!(
                    chunk.metadata.get("layer").map(String::as_str),
                    Some("typed" | "ledger")
                ) {
                    agent.insert(chunk.id.clone(), chunk.clone());
                }
                private.insert(chunk.id.clone(), chunk);
            },
        );
        let full = bootstrap || fingerprints.keys().all(|name| changed.contains(name));
        save_census(&private_path, &census, full)?;
        self.write_words(
            &private_path,
            template,
            private.into_values().collect(),
            &meter,
            &changed,
            &fingerprints,
            &mappings,
            bootstrap,
        )?;
        self.write_words(
            &agent_path,
            template,
            agent.into_values().collect(),
            &meter,
            &changed,
            &fingerprints,
            &mappings,
            bootstrap,
        )?;
        LightStore::open(&self.store.light_path())?.prepare_query(self.embedder.as_ref())?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn write_words(
        &self,
        path: &Path,
        template: &GenerationManifest,
        chunks: Vec<Chunk>,
        meter: &CostMeter,
        changed: &HashSet<String>,
        fingerprints: &BTreeMap<String, String>,
        mappings: &BTreeMap<String, (String, String, String)>,
        bootstrap: bool,
    ) -> Result<()> {
        crate::store::ensure_private_dir(path.parent().expect("store parent"))?;
        let mut store = LightStore::open(path)?;
        let old = store.manifest()?;
        let Some((private_path, agent_path)) = self.private_stores() else {
            return Ok(());
        };
        let shared = if path == agent_path {
            Some(LightStore::open(&private_path)?)
        } else {
            None
        };
        let mut vectors = BTreeMap::new();
        let mut calls = 0;
        let mut new_files = HashSet::new();
        for chunk in &chunks {
            let prior = if old
                .as_ref()
                .is_some_and(|m| m.embedding_reuse_identity == template.embedding_reuse_identity)
            {
                store
                    .content_vectors(std::slice::from_ref(chunk))?
                    .remove(&chunk.id)
            } else {
                None
            };
            let prior = if prior.is_none() {
                if let Some(shared) = &shared {
                    if shared.manifest()?.is_some_and(|m| {
                        m.embedding_reuse_identity == template.embedding_reuse_identity
                    }) {
                        shared
                            .content_vectors(std::slice::from_ref(chunk))?
                            .remove(&chunk.id)
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                prior
            };
            let vector = match prior {
                Some(v) => v,
                None => {
                    calls += 1;
                    new_files.insert(chunk.file_path.clone());
                    let mut output = self
                        .embedder
                        .embed_batch(std::slice::from_ref(&chunk.content))?;
                    if output.len() != 1
                        || output[0].len() != self.embedder.dimensions()
                        || output[0].iter().any(|v| !v.is_finite())
                    {
                        return Err(Error::Embedding(
                            "private reader embedding shape or values are invalid".into(),
                        ));
                    }
                    output.pop().expect("one embedding validated above")
                }
            };
            vectors.insert(chunk.id.clone(), vector);
        }
        let mut grouped = BTreeMap::<String, Vec<&Chunk>>::new();
        for chunk in &chunks {
            grouped
                .entry(chunk.file_path.clone())
                .or_default()
                .push(chunk);
        }
        let files = grouped
            .into_iter()
            .map(|(path, parts)| FileRecord {
                path,
                corpus: crate::types::CorpusKind::Conversation,
                content_hash: blake3::hash(
                    parts
                        .iter()
                        .map(|c| c.content_hash.as_str())
                        .collect::<String>()
                        .as_bytes(),
                )
                .to_hex()
                .to_string(),
                size_bytes: parts.iter().map(|c| c.content.len() as u64).sum(),
                modified_at_unix_ms: 0,
                chunk_ids: parts.iter().map(|c| c.id.clone()).collect(),
            })
            .collect::<Vec<_>>();
        let mut manifest = template.clone();
        manifest.generation_id = uuid::Uuid::new_v4().to_string();
        manifest.file_count = files.len() as u64;
        manifest.chunk_count = chunks.len() as u64;
        manifest.embedding_count = vectors.len() as u64;
        manifest.policy_census = None;
        manifest.cost = meter.finish(calls, new_files.len() as u64, self.embedder.identity());
        manifest.source_digest = crate::store::source_digest(&files);
        if bootstrap {
            store.replace(&manifest, &files, &chunks, &vectors)?;
        } else {
            let mut scopes = files.iter().map(|f| f.path.clone()).collect::<Vec<_>>();
            let mut st = store
                .connection
                .prepare("SELECT path FROM native_records WHERE source=?1")
                .map_err(|e| Error::Storage(e.to_string()))?;
            for source in changed {
                for path in st
                    .query_map([source], |r| r.get::<_, String>(0))
                    .map_err(|e| Error::Storage(e.to_string()))?
                {
                    scopes.push(path.map_err(|e| Error::Storage(e.to_string()))?);
                }
            }
            drop(st);
            scopes.sort();
            scopes.dedup();
            manifest = store.apply_delta_scopes(
                &scopes.iter().map(String::as_str).collect::<Vec<_>>(),
                &files,
                &chunks,
                &vectors,
                manifest,
            )?;
        }
        let tx = store
            .connection
            .unchecked_transaction()
            .map_err(|e| Error::Storage(e.to_string()))?;
        if bootstrap {
            tx.execute("DELETE FROM native_records", [])
                .map_err(|e| Error::Storage(e.to_string()))?;
            tx.execute("DELETE FROM native_sources", [])
                .map_err(|e| Error::Storage(e.to_string()))?;
        }
        for source in changed {
            tx.execute("DELETE FROM native_records WHERE source=?1", [source])
                .map_err(|e| Error::Storage(e.to_string()))?;
            tx.execute("DELETE FROM native_sources WHERE path=?1", [source])
                .map_err(|e| Error::Storage(e.to_string()))?;
            if let Some(stamp) = fingerprints.get(source) {
                tx.execute(
                    "INSERT INTO native_sources VALUES(?1,?2)",
                    rusqlite::params![source, stamp],
                )
                .map_err(|e| Error::Storage(e.to_string()))?;
            }
        }
        for file in &files {
            if let Some((source, session, kind)) = mappings.get(&file.path) {
                tx.execute(
                    "INSERT OR REPLACE INTO native_records VALUES(?1,?2,?3,?4)",
                    rusqlite::params![source, file.path, session, kind],
                )
                .map_err(|e| Error::Storage(e.to_string()))?;
            }
        }
        tx.commit().map_err(|e| Error::Storage(e.to_string()))?;
        manifest.cost = meter.finish(calls, new_files.len() as u64, self.embedder.identity());
        store.set_manifest(&manifest)?;
        store.prepare_query(self.embedder.as_ref())?;
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .at(path)?;
        Ok(())
    }
}

/// The readers' counts of the last words pass (omissions and rejected corrections by reason),
/// kept beside the private store so a rejected correction can be found after the checkpoint.
/// `full` marks a pass that read every source.
fn save_census(private: &Path, census: &readers::Census, full: bool) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let target = private.with_file_name("words.census.json");
    let staged = private.with_file_name(format!(".words.census.{}.json", std::process::id()));
    let bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "reader_version": readers::READER_VERSION,
        "full": full,
        "census": census,
    }))?;
    let _ = std::fs::remove_file(&staged);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged)
        .at(&staged)?;
    file.write_all(&bytes).at(&staged)?;
    file.sync_all().at(&staged)?;
    std::fs::rename(&staged, &target).at(&target)
}
