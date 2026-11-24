//! Immutable generation storage with atomic current-pointer activation.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{Error, IoContext, Result};
use crate::types::{Chunk, FileRecord, GenerationPrunePlan, GenerationPruneReceipt, StatusInfo};

const FORMAT_VERSION: u32 = 1;

/// Actual process measurements; peak RSS is the lifetime high-water mark.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GenerationCost {
    pub wall_seconds: f64,
    pub cpu_seconds: f64,
    pub peak_resident_bytes: u64,
    pub threads: u64,
    pub files_embedded: u64,
    pub chunks_embedded: u64,
    pub embedder_identity: String,
}

pub(crate) struct CostMeter {
    started: std::time::Instant,
    cpu: f64,
}
impl CostMeter {
    pub(crate) fn start() -> Self {
        Self {
            started: std::time::Instant::now(),
            cpu: cpu_seconds(),
        }
    }
    pub(crate) fn finish(&self, chunks: u64, files: u64, identity: String) -> GenerationCost {
        let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
        let value = |key: &str| {
            status
                .lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
                .unwrap_or(0)
        };
        GenerationCost {
            wall_seconds: self.started.elapsed().as_secs_f64(),
            cpu_seconds: (cpu_seconds() - self.cpu).max(0.0),
            peak_resident_bytes: value("VmHWM:") * 1024,
            threads: value("Threads:"),
            files_embedded: files,
            chunks_embedded: chunks,
            embedder_identity: identity,
        }
    }
}
fn cpu_seconds() -> f64 {
    // Linux stat: own user/system plus reaped children's user/system ticks.
    let stat = fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let fields = stat
        .rsplit_once(") ")
        .map_or("", |(_, s)| s)
        .split_whitespace()
        .collect::<Vec<_>>();
    // Linux exports USER_HZ=100 in /proc regardless of the kernel scheduler tick.
    [11, 12, 13, 14]
        .iter()
        .filter_map(|i| fields.get(*i)?.parse::<f64>().ok())
        .sum::<f64>()
        / 100.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerationManifest {
    #[serde(default)]
    pub cost: GenerationCost,
    #[serde(default)]
    pub omissions: Vec<crate::types::SourceOmission>,
    #[serde(default)]
    pub embedding_reuse_identity: Option<crate::types::EmbeddingReuseIdentity>,
    pub format_version: u32,
    pub generation_id: String,
    pub created_at_unix_ms: i64,
    pub model_identity: String,
    pub embedding_dimensions: usize,
    pub file_count: u64,
    pub chunk_count: u64,
    pub embedding_count: u64,
    pub source_digest: String,
    /// Policy v2 census of the walk that produced this generation; older manifests read as None.
    #[serde(default)]
    pub policy_census: Option<crate::policy_v2::PolicyCensus>,
}

#[derive(Debug, Clone)]
pub struct Generation {
    pub manifest: GenerationManifest,
    pub files: Vec<FileRecord>,
    pub chunks: Vec<Chunk>,
    pub embeddings: BTreeMap<String, Vec<f32>>,
    // Read-only directory locks survive cloning and protect loaded bytes from pruning.
    pub(crate) _reader: Arc<fs::File>,
}

#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
    /// `indexing.store = "light"`: one SQLite database holds the current generation.
    light: bool,
}

/// Point-in-time, bounded read-only comparison of admitted files, never corpus discovery.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceObservation {
    pub schema_version: u32,
    pub generation_id: Option<String>,
    pub generation_source_digest: Option<String>,
    pub freshness: String,
    pub checked_bytes: u64,
    pub sources: Vec<SourceComparison>,
    pub omissions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceComparison {
    pub admitted_path: String,
    pub admitted_blake3: String,
    pub current_blake3: Option<String>,
    pub state: String,
}

impl Store {
    #[must_use]
    pub fn new(project_root: &Path) -> Self {
        // Readers without a config (client observation, source observation) follow the
        // backend marker the last committing engine left.
        let root = project_root.join(".lorengine/index");
        let light = fs::read_to_string(root.join("backend")).is_ok_and(|v| v.trim() == "light");
        Self { root, light }
    }

    #[must_use]
    pub fn with_backend(project_root: &Path, light: bool) -> Self {
        Self {
            root: project_root.join(".lorengine/index"),
            light,
        }
    }

    #[must_use]
    pub fn is_light(&self) -> bool {
        self.light
    }

    #[must_use]
    pub fn light_path(&self) -> PathBuf {
        self.root.join("light.sqlite")
    }

    fn light_build_path(&self) -> PathBuf {
        self.root.join("light.building")
    }

    /// Record an unfinished light-store full build; it stays until the final publication,
    /// so a stopped build still reads as building.
    pub fn mark_light_build(&self, progress: &crate::types::BuildProgress) -> Result<()> {
        fs::create_dir_all(&self.root).at(&self.root)?;
        let path = self.light_build_path();
        let tmp = self.root.join(".light.building.tmp");
        let bytes =
            serde_json::to_vec(progress).map_err(|error| Error::Storage(error.to_string()))?;
        write_bytes(&tmp, &bytes)?;
        fs::rename(&tmp, &path).at(&path)
    }

    pub fn clear_light_build(&self) -> Result<()> {
        let path = self.light_build_path();
        match fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(Error::Io {
                path,
                source: error,
            }),
            _ => Ok(()),
        }
    }

    fn light_build(&self) -> Option<crate::types::BuildProgress> {
        fs::read(self.light_build_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    }

    fn light_exists(&self) -> bool {
        fs::symlink_metadata(self.light_path()).is_ok()
    }

    fn write_backend_marker(&self) -> Result<()> {
        let marker = self.root.join("backend");
        if self.light {
            if fs::read_to_string(&marker).is_ok_and(|v| v.trim() == "light") {
                return Ok(());
            }
            let temporary = self
                .root
                .join(format!(".backend-{}.tmp", Uuid::new_v4().simple()));
            write_bytes(&temporary, b"light\n")?;
            fs::rename(&temporary, &marker).at(&marker)
        } else if fs::symlink_metadata(&marker).is_ok() {
            fs::remove_file(&marker).at(&marker)
        } else {
            Ok(())
        }
    }

    /// Stored manifest only: no chunk, file or vector rows are read.
    pub fn light_manifest(&self) -> Result<Option<GenerationManifest>> {
        if !self.light_exists() {
            return Ok(None);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        crate::light_store::LightStore::open_read_only(&self.light_path(), deadline)?.manifest()
    }

    /// Apply one scope's replacement rows to the light store in a single transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_light_delta(
        &self,
        scope: &str,
        files: &[FileRecord],
        chunks: &[Chunk],
        embeddings: &BTreeMap<String, Vec<f32>>,
        model_identity: String,
        dimensions: usize,
        omissions: Vec<crate::types::SourceOmission>,
        embedding_reuse_identity: Option<crate::types::EmbeddingReuseIdentity>,
    ) -> Result<GenerationManifest> {
        self.commit_light_scopes(
            &[scope],
            files,
            chunks,
            embeddings,
            model_identity,
            dimensions,
            omissions,
            embedding_reuse_identity,
            None,
        )
    }

    /// Several scopes in one transaction; a build checkpoint or the final stale-file removal.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_light_scopes(
        &self,
        scopes: &[&str],
        files: &[FileRecord],
        chunks: &[Chunk],
        embeddings: &BTreeMap<String, Vec<f32>>,
        model_identity: String,
        dimensions: usize,
        omissions: Vec<crate::types::SourceOmission>,
        embedding_reuse_identity: Option<crate::types::EmbeddingReuseIdentity>,
        policy_census: Option<crate::policy_v2::PolicyCensus>,
    ) -> Result<GenerationManifest> {
        let lock = self.acquire_mutation_lock()?;
        let mut light = crate::light_store::LightStore::open(&self.light_path())?;
        let manifest = light.apply_delta_scopes(
            scopes,
            files,
            chunks,
            embeddings,
            GenerationManifest {
                cost: GenerationCost::default(),
                omissions,
                embedding_reuse_identity,
                format_version: FORMAT_VERSION,
                generation_id: format!("{}-{}", now_unix_ms(), Uuid::new_v4().simple()),
                created_at_unix_ms: now_unix_ms(),
                model_identity,
                embedding_dimensions: dimensions,
                file_count: 0,
                chunk_count: 0,
                embedding_count: 0,
                source_digest: String::new(),
                policy_census,
            },
        )?;
        self.write_backend_marker()?;
        FileExt::unlock(&lock).map_err(|error| Error::Storage(error.to_string()))?;
        Ok(manifest)
    }

    pub(crate) fn record_cost(
        &self,
        mut manifest: GenerationManifest,
        cost: GenerationCost,
    ) -> Result<GenerationManifest> {
        manifest.cost = cost;
        if self.light {
            crate::light_store::LightStore::open(&self.light_path())?.set_manifest(&manifest)?;
        } else {
            let folder = self.generations().join(&manifest.generation_id);
            let staged = folder.join(format!(".cost-{}.json", Uuid::new_v4().simple()));
            write_json(&staged, &manifest)?;
            fs::rename(&staged, folder.join("manifest.json")).at(&staged)?;
        }
        Ok(manifest)
    }

    pub fn light_file_paths(&self) -> Result<Vec<String>> {
        if !self.light_exists() {
            return Ok(Vec::new());
        }
        crate::light_store::LightStore::open(&self.light_path())?.file_paths()
    }

    /// Stored vectors for these chunk ids (light store), so unchanged chunks are not re-embedded.
    pub fn light_vectors(&self, ids: &[&str]) -> Result<BTreeMap<String, Vec<f32>>> {
        if !self.light_exists() {
            return Ok(BTreeMap::new());
        }
        crate::light_store::LightStore::open(&self.light_path())?.vectors_for(ids)
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn generations(&self) -> PathBuf {
        self.root.join("generations")
    }

    fn current_pointer(&self) -> PathBuf {
        self.root.join("current")
    }

    fn mutation_lock(&self) -> PathBuf {
        self.root.join("mutation.lock")
    }

    fn acquire_mutation_lock(&self) -> Result<fs::File> {
        ensure_private_dir(&self.root)?;
        let lock_path = self.mutation_lock();
        if fs::symlink_metadata(&lock_path)
            .is_ok_and(|m| m.file_type().is_symlink() || !m.is_file())
        {
            return Err(Error::Storage("unsafe mutation lock".into()));
        }
        let lock = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .at(&lock_path)?;
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600)).at(&lock_path)?;
        lock.try_lock_exclusive().map_err(|_| Error::MutationBusy)?;
        Ok(lock)
    }

    pub fn active_generation_id(&self) -> Result<Option<String>> {
        if self.light {
            return Ok(self.light_manifest()?.map(|m| m.generation_id));
        }
        let pointer = self.current_pointer();
        let metadata = match fs::symlink_metadata(&pointer) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(Error::Io {
                    path: pointer,
                    source,
                })
            }
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(Error::Storage(
                "current generation pointer is not a regular file".into(),
            ));
        }
        let value = fs::read_to_string(&pointer).at(&pointer)?.trim().to_owned();
        if value.is_empty() {
            Err(Error::Storage("empty current generation pointer".into()))
        } else {
            validate_generation_id(&value)?;
            Ok(Some(value))
        }
    }

    pub fn load_current(&self) -> Result<Option<Generation>> {
        let Some(id) = self.active_generation_id()? else {
            return Ok(None);
        };
        match self.load(&id) {
            Ok(generation) => Ok(Some(generation)),
            Err(error) => {
                // A writer may publish and prune the old pointer before we pin it.
                // Retry only a changed pointer; preserve errors for a corrupt current.
                if self.active_generation_id()?.as_deref() != Some(&id) {
                    let Some(next) = self.active_generation_id()? else {
                        return Ok(None);
                    };
                    self.load(&next).map(Some)
                } else {
                    Err(error)
                }
            }
        }
    }

    pub fn load(&self, id: &str) -> Result<Generation> {
        validate_generation_id(id)?;
        if self.light {
            return self.load_light(id);
        }
        let generations = self.generations();
        let parent_meta = fs::symlink_metadata(&generations).at(&generations)?;
        if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
            return Err(Error::Storage("unsafe generations directory".into()));
        }
        let directory = generations.join(id);
        let metadata = fs::symlink_metadata(&directory).at(&directory)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(Error::Storage(format!(
                "generation `{id}` is not a regular directory"
            )));
        }
        let reader = fs::File::open(&directory).at(&directory)?;
        FileExt::try_lock_shared(&reader).map_err(|_| Error::MutationBusy)?;
        let manifest: GenerationManifest = read_json(&directory.join("manifest.json"))
            .map_err(|error| Error::Storage(error.to_string()))?;
        if manifest.format_version != FORMAT_VERSION || manifest.generation_id != id {
            return Err(Error::Storage(format!(
                "invalid generation manifest `{id}`"
            )));
        }
        let files: Vec<FileRecord> = read_json(&directory.join("files.json"))
            .map_err(|error| Error::Storage(error.to_string()))?;
        let chunks: Vec<Chunk> = read_json(&directory.join("chunks.json"))
            .map_err(|error| Error::Storage(error.to_string()))?;
        let embeddings: BTreeMap<String, Vec<f32>> = read_json(&directory.join("embeddings.json"))
            .map_err(|error| Error::Storage(error.to_string()))?;
        validate_generation(&manifest, &files, &chunks, &embeddings)?;
        Ok(Generation {
            manifest,
            files,
            chunks,
            embeddings,
            _reader: Arc::new(reader),
        })
    }

    fn load_light(&self, id: &str) -> Result<Generation> {
        let path = self.light_path();
        let reader = fs::File::open(&path).at(&path)?;
        let light = crate::light_store::LightStore::open(&path)?;
        let (manifest, files, chunks, embeddings) = light.load_all()?;
        if manifest.generation_id != id {
            return Err(Error::Storage(format!(
                "light store generation is not `{id}`"
            )));
        }
        validate_generation(&manifest, &files, &chunks, &embeddings)?;
        Ok(Generation {
            manifest,
            files,
            chunks,
            embeddings,
            _reader: Arc::new(reader),
        })
    }

    /// Write and activate a complete generation. Partial data is never made current.
    pub fn commit(
        &self,
        files: Vec<FileRecord>,
        chunks: Vec<Chunk>,
        embeddings: BTreeMap<String, Vec<f32>>,
        model_identity: String,
        dimensions: usize,
    ) -> Result<GenerationManifest> {
        self.commit_with_metadata(
            files,
            chunks,
            embeddings,
            model_identity,
            dimensions,
            vec![],
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn commit_with_metadata(
        &self,
        files: Vec<FileRecord>,
        chunks: Vec<Chunk>,
        embeddings: BTreeMap<String, Vec<f32>>,
        model_identity: String,
        dimensions: usize,
        omissions: Vec<crate::types::SourceOmission>,
        embedding_reuse_identity: Option<crate::types::EmbeddingReuseIdentity>,
    ) -> Result<GenerationManifest> {
        self.commit_with_census(
            files,
            chunks,
            embeddings,
            model_identity,
            dimensions,
            omissions,
            embedding_reuse_identity,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn commit_with_census(
        &self,
        files: Vec<FileRecord>,
        chunks: Vec<Chunk>,
        embeddings: BTreeMap<String, Vec<f32>>,
        model_identity: String,
        dimensions: usize,
        omissions: Vec<crate::types::SourceOmission>,
        embedding_reuse_identity: Option<crate::types::EmbeddingReuseIdentity>,
        policy_census: Option<crate::policy_v2::PolicyCensus>,
    ) -> Result<GenerationManifest> {
        let lock = self.acquire_mutation_lock()?;
        if self.light {
            let manifest = GenerationManifest {
                cost: GenerationCost::default(),
                source_digest: source_digest(&files),
                omissions,
                embedding_reuse_identity,
                format_version: FORMAT_VERSION,
                generation_id: format!("{}-{}", now_unix_ms(), Uuid::new_v4().simple()),
                created_at_unix_ms: now_unix_ms(),
                model_identity,
                embedding_dimensions: dimensions,
                file_count: files.len() as u64,
                chunk_count: chunks.len() as u64,
                embedding_count: embeddings.len() as u64,
                policy_census,
            };
            crate::light_store::LightStore::open(&self.light_path())?.replace(
                &manifest,
                &files,
                &chunks,
                &embeddings,
            )?;
            self.write_backend_marker()?;
            FileExt::unlock(&lock).map_err(|error| Error::Storage(error.to_string()))?;
            return Ok(manifest);
        }
        ensure_private_dir(&self.generations())?;

        let generation_id = format!("{}-{}", now_unix_ms(), Uuid::new_v4().simple());
        let temporary = self.generations().join(format!(".{generation_id}.tmp"));
        let final_path = self.generations().join(&generation_id);
        if temporary.exists() {
            fs::remove_dir_all(&temporary).at(&temporary)?;
        }
        ensure_private_dir(&temporary)?;
        let source_digest = source_digest(&files);
        let manifest = GenerationManifest {
            cost: GenerationCost::default(),
            omissions,
            embedding_reuse_identity,
            format_version: FORMAT_VERSION,
            generation_id: generation_id.clone(),
            created_at_unix_ms: now_unix_ms(),
            model_identity,
            embedding_dimensions: dimensions,
            file_count: files.len().try_into().unwrap_or(u64::MAX),
            chunk_count: chunks.len().try_into().unwrap_or(u64::MAX),
            embedding_count: embeddings.len().try_into().unwrap_or(u64::MAX),
            source_digest,
            policy_census,
        };
        validate_generation(&manifest, &files, &chunks, &embeddings)?;
        write_json(&temporary.join("files.json"), &files)?;
        write_json(&temporary.join("chunks.json"), &chunks)?;
        write_json(&temporary.join("embeddings.json"), &embeddings)?;
        write_json(&temporary.join("manifest.json"), &manifest)?;
        fs::File::open(&temporary)
            .at(&temporary)?
            .sync_all()
            .at(&temporary)?;
        fs::rename(&temporary, &final_path).at(&final_path)?;
        fs::File::open(self.generations())
            .at(self.generations())?
            .sync_all()
            .at(self.generations())?;

        let pointer = self.current_pointer();
        let pointer_tmp = self.root.join(format!(".current-{generation_id}.tmp"));
        write_bytes(&pointer_tmp, format!("{generation_id}\n").as_bytes())?;
        fs::rename(&pointer_tmp, &pointer).at(&pointer)?;
        fs::File::open(&self.root)
            .at(&self.root)?
            .sync_all()
            .at(&self.root)?;
        self.write_backend_marker()?;
        FileExt::unlock(&lock).map_err(|error| Error::Storage(error.to_string()))?;
        Ok(manifest)
    }

    pub fn status(&self) -> Result<StatusInfo> {
        if self.light {
            let manifest = self.light_manifest()?;
            let build = self.light_build();
            let pipeline_status = match (&build, &manifest) {
                (Some(_), _) => "building",
                (None, Some(_)) => "ready",
                (None, None) => "empty",
            };
            return Ok(StatusInfo {
                queryable: build.is_none()
                    && manifest
                        .as_ref()
                        .is_some_and(|m| m.chunk_count > 0 && m.chunk_count == m.embedding_count),
                generation_id: manifest.as_ref().map(|m| m.generation_id.clone()),
                file_count: manifest.as_ref().map_or(0, |m| m.file_count),
                chunk_count: manifest.as_ref().map_or(0, |m| m.chunk_count),
                embedding_count: manifest.as_ref().map_or(0, |m| m.embedding_count),
                storage_bytes: directory_size(&self.root),
                pipeline_status: pipeline_status.into(),
                last_indexed_at_unix_ms: manifest.as_ref().map_or(0, |m| m.created_at_unix_ms),
                active_job: None,
                build,
            });
        }
        let Some(generation) = self.load_current()? else {
            return Ok(StatusInfo {
                generation_id: None,
                file_count: 0,
                chunk_count: 0,
                embedding_count: 0,
                storage_bytes: directory_size(&self.root),
                queryable: false,
                pipeline_status: "empty".into(),
                last_indexed_at_unix_ms: 0,
                active_job: None,
                build: None,
            });
        };
        Ok(StatusInfo {
            generation_id: Some(generation.manifest.generation_id),
            file_count: generation.manifest.file_count,
            chunk_count: generation.manifest.chunk_count,
            embedding_count: generation.manifest.embedding_count,
            storage_bytes: directory_size(&self.root),
            queryable: !generation.chunks.is_empty()
                && generation.chunks.len() == generation.embeddings.len(),
            pipeline_status: "ready".into(),
            last_indexed_at_unix_ms: generation.manifest.created_at_unix_ms,
            active_job: None,
            build: None,
        })
    }

    pub fn generation_ids(&self) -> Result<Vec<String>> {
        if self.light {
            return Ok(self.active_generation_id()?.into_iter().collect());
        }
        let directory = self.generations();
        match fs::symlink_metadata(&directory) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(Error::Storage("unsafe generations directory".into()))
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => {
                return Err(Error::Io {
                    path: directory,
                    source,
                })
            }
        }
        let mut values = fs::read_dir(&directory)
            .at(&directory)?
            .filter_map(std::result::Result::ok)
            .filter(|entry| {
                entry
                    .file_type()
                    .ok()
                    .is_some_and(|file_type| file_type.is_dir() && !file_type.is_symlink())
            })
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| !name.starts_with('.'))
            .collect::<Vec<_>>();
        values.sort();
        values.reverse();
        Ok(values)
    }

    /// Compare only this immutable generation's admitted project-relative raw files.
    /// No refresh, directory scan, daemon call, embedding or write occurs. Caller binds
    /// a query receipt by supplying its generation ID; None observes current instead.
    pub fn observe_sources(
        &self,
        id: Option<&str>,
        max_files: usize,
        max_bytes: u64,
    ) -> Result<SourceObservation> {
        use std::io::Read;
        use std::path::Component;
        let generation = match id {
            Some(id) => Some(self.load(id)?),
            None => self.load_current()?,
        };
        let mut observation = SourceObservation { schema_version: 1, generation_id: None,
            generation_source_digest: None, freshness: "unknown".into(), checked_bytes: 0,
            sources: vec![], omissions: vec!["Scope is admitted relative files only; unadmitted additions and external originals are not scanned. Digests are point-in-time observations, not a freshness lease.".into()] };
        let Some(generation) = generation else {
            observation.omissions.push("no generation".into());
            return Ok(observation);
        };
        observation.generation_id = Some(generation.manifest.generation_id.clone());
        observation.generation_source_digest = Some(generation.manifest.source_digest.clone());
        let project = self
            .root
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| Error::Storage("missing project root".into()))?;
        let mut uncertain = generation.files.is_empty();
        let mut stale = false;
        for (rank, record) in generation.files.iter().enumerate() {
            let mut item = SourceComparison {
                admitted_path: record.path.clone(),
                admitted_blake3: record.content_hash.clone(),
                current_blake3: None,
                state: "omitted".into(),
            };
            if rank >= max_files {
                uncertain = true;
                observation
                    .omissions
                    .push(format!("{}: file budget", record.path));
                observation.sources.push(item);
                continue;
            }
            let relative = Path::new(&record.path);
            if relative
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
            {
                uncertain = true;
                observation
                    .omissions
                    .push(format!("{}: unsafe relative locator", record.path));
                observation.sources.push(item);
                continue;
            }
            let mut path = project.to_path_buf();
            let mut unsafe_path = false;
            for component in relative.components() {
                path.push(component);
                match fs::symlink_metadata(&path) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        unsafe_path = true;
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                    Err(_) => {
                        unsafe_path = true;
                        break;
                    }
                    _ => {}
                }
            }
            if unsafe_path {
                uncertain = true;
                observation.omissions.push(format!(
                    "{}: symlink or inaccessible component",
                    record.path
                ));
                observation.sources.push(item);
                continue;
            }
            match fs::File::open(project.join(relative)) {
                Ok(file) => {
                    let meta = file.metadata().at(&path)?;
                    let remaining = max_bytes.saturating_sub(observation.checked_bytes);
                    if !meta.is_file() || meta.len() > remaining {
                        uncertain = true;
                        observation
                            .omissions
                            .push(format!("{}: non-file or byte budget", record.path));
                    } else {
                        let mut bytes = Vec::new();
                        match file
                            .take(remaining.saturating_add(1))
                            .read_to_end(&mut bytes)
                        {
                            Ok(_) if bytes.len() as u64 <= remaining => {
                                observation.checked_bytes += bytes.len() as u64;
                                let digest = blake3::hash(&bytes).to_hex().to_string();
                                item.state = if digest == record.content_hash {
                                    "matches"
                                } else {
                                    stale = true;
                                    "changed"
                                }
                                .into();
                                item.current_blake3 = Some(digest);
                            }
                            _ => {
                                uncertain = true;
                                observation.omissions.push(format!(
                                    "{}: read failed or growing source exceeded budget",
                                    record.path
                                ));
                            }
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    stale = true;
                    item.state = "missing".into();
                }
                Err(_) => {
                    uncertain = true;
                    observation
                        .omissions
                        .push(format!("{}: unreadable", record.path));
                }
            }
            observation.sources.push(item);
        }
        observation.freshness = if stale {
            "stale"
        } else if uncertain {
            "unknown"
        } else {
            "current_admitted_files"
        }
        .into();
        Ok(observation)
    }

    /// Legacy maintenance is a preview. Applying requires a separately revalidated plan.
    pub fn prune(
        &self,
        retain: usize,
        age: u64,
        protected: &[String],
        invalid: bool,
    ) -> Result<Vec<String>> {
        Ok(self.plan_prune(retain, age, protected, invalid)?.candidates)
    }

    pub fn plan_prune(
        &self,
        retain: usize,
        age: u64,
        protected: &[String],
        invalid: bool,
    ) -> Result<GenerationPrunePlan> {
        let current = self.active_generation_id()?;
        let ids = self.generation_ids()?;
        let mut kept = protected.to_vec();
        for id in &kept {
            validate_generation_id(id)?;
        }
        if let Some(id) = &current {
            validate_generation_id(id)?;
            kept.push(id.clone());
        }
        let mut candidates = Vec::new();
        let minimum_age = i64::try_from(age).unwrap_or(i64::MAX).saturating_mul(1000);
        let effective_retain = retain.max(3);
        let mut valid_rank = 0;
        for id in ids {
            validate_generation_id(&id)?;
            let loaded = self.load(&id);
            let within_floor = loaded.is_ok() && valid_rank < effective_retain;
            if loaded.is_ok() {
                valid_rank += 1;
            }
            if within_floor || kept.contains(&id) {
                kept.push(id);
                continue;
            }
            let eligible = match &loaded {
                Ok(g) => now_unix_ms().saturating_sub(g.manifest.created_at_unix_ms) >= minimum_age,
                Err(_) => invalid,
            };
            drop(loaded);
            let directory = self.generations().join(&id);
            let lock = fs::File::open(&directory).at(&directory)?;
            if !eligible || FileExt::try_lock_exclusive(&lock).is_err() {
                kept.push(id);
                continue;
            }
            // Unreadable manifests are retained as failure evidence even when invalid is selected.
            if read_manifest_digest(&directory).is_err() {
                kept.push(id);
                continue;
            }
            candidates.push(id);
        }
        candidates.sort();
        kept.sort();
        kept.dedup();
        let digest = self.prune_digest(&candidates)?;
        Ok(GenerationPrunePlan {
            schema_version: 1,
            plan_id: Uuid::new_v4().to_string(),
            active_generation_id: current,
            candidates,
            protected_generations: kept,
            candidate_digest: digest,
            will_write: false,
            blocked: false,
            reasons: if retain < 3 {
                vec![format!("requested retain_generations={retain} is below the hard floor 3; effective retention=3")]
            } else {
                vec![]
            },
        })
    }

    fn prune_digest(&self, candidates: &[String]) -> Result<String> {
        let mut pairs = Vec::new();
        for id in candidates {
            validate_generation_id(id)?;
            pairs.push(format!(
                "{}\0{}",
                id,
                read_manifest_digest(&self.generations().join(id))?
            ));
        }
        pairs.sort();
        Ok(blake3::hash(pairs.join("\n").as_bytes())
            .to_hex()
            .to_string())
    }

    pub fn apply_prune(
        &self,
        plan: &GenerationPrunePlan,
        retain: usize,
        age: u64,
        protected: &[String],
        invalid: bool,
    ) -> Result<GenerationPruneReceipt> {
        if plan.schema_version != 1 || plan.plan_id.is_empty() || plan.will_write || plan.blocked {
            return Err(Error::InvalidInput("invalid prune preview".into()));
        }
        let fresh = self.plan_prune(retain, age, protected, invalid)?;
        if plan.active_generation_id != fresh.active_generation_id
            || plan.candidates != fresh.candidates
            || plan.protected_generations != fresh.protected_generations
            || plan.candidate_digest != fresh.candidate_digest
        {
            return Err(Error::InvalidInput(
                "prune preview changed; obtain a fresh plan".into(),
            ));
        }
        if plan.candidates.is_empty() {
            return Ok(GenerationPruneReceipt {
                schema_version: 1,
                plan_id: plan.plan_id.clone(),
                deleted_generations: vec![],
                retained_generations: fresh.protected_generations,
                completed: true,
                reasons: vec![],
            });
        }
        let _writer = self.acquire_mutation_lock()?;
        let under_lock = self.plan_prune(retain, age, protected, invalid)?;
        if plan.active_generation_id != under_lock.active_generation_id
            || plan.candidates != under_lock.candidates
            || plan.protected_generations != under_lock.protected_generations
            || plan.candidate_digest != under_lock.candidate_digest
        {
            return Err(Error::InvalidInput(
                "prune preview changed under publication lock".into(),
            ));
        }
        // Hold every exclusive directory lease before the first deletion. A newly pinned
        // reader invalidates the whole operation, never a prefix of its generation set.
        let mut locks = Vec::new();
        for id in &plan.candidates {
            let directory = self.generations().join(id);
            let metadata = fs::symlink_metadata(&directory).at(&directory)?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(Error::Storage("unsafe generation path".into()));
            }
            let lock = fs::File::open(&directory).at(&directory)?;
            FileExt::try_lock_exclusive(&lock).map_err(|_| Error::MutationBusy)?;
            locks.push(lock);
        }
        if self.prune_digest(&plan.candidates)? != plan.candidate_digest {
            return Err(Error::InvalidInput("prune manifest changed".into()));
        }
        let mut receipt = GenerationPruneReceipt {
            schema_version: 1,
            plan_id: plan.plan_id.clone(),
            deleted_generations: vec![],
            retained_generations: fresh.protected_generations,
            completed: true,
            reasons: vec![],
        };
        for (index, id) in plan.candidates.iter().enumerate() {
            if let Err(error) = fs::remove_dir_all(self.generations().join(id)) {
                receipt.completed = false;
                receipt
                    .retained_generations
                    .extend_from_slice(&plan.candidates[index..]);
                receipt
                    .reasons
                    .push(format!("{id}: {error}; obtain a fresh plan before retry"));
                break;
            }
            receipt.deleted_generations.push(id.clone());
        }
        if let Err(error) = fs::File::open(self.generations()).and_then(|f| f.sync_all()) {
            receipt.completed = false;
            receipt
                .reasons
                .push(format!("prune directory sync: {error}"));
        }
        drop(locks);
        Ok(receipt)
    }
}

pub(crate) fn validate_generation(
    manifest: &GenerationManifest,
    files: &[FileRecord],
    chunks: &[Chunk],
    embeddings: &BTreeMap<String, Vec<f32>>,
) -> Result<()> {
    if manifest.file_count != files.len() as u64
        || manifest.chunk_count != chunks.len() as u64
        || manifest.embedding_count != embeddings.len() as u64
    {
        return Err(Error::Storage("generation count mismatch".into()));
    }
    if manifest.embedding_dimensions == 0 || manifest.model_identity.trim().is_empty() {
        return Err(Error::Storage(
            "generation model metadata is invalid".into(),
        ));
    }
    if manifest.source_digest != source_digest(files) {
        return Err(Error::Storage("generation source digest mismatch".into()));
    }

    let mut chunk_by_id = std::collections::HashMap::new();
    for chunk in chunks {
        if let Some(reference) = &chunk.source_reference {
            reference
                .validate()
                .map_err(|error| Error::Storage(error.to_string()))?;
        }
        if chunk.line_start == 0 || chunk.line_end < chunk.line_start || chunk.content.is_empty() {
            return Err(Error::Storage(format!(
                "invalid chunk range/content for {}",
                chunk.id
            )));
        }
        let content_hash = blake3::hash(chunk.content.as_bytes()).to_hex().to_string();
        if content_hash != chunk.content_hash {
            return Err(Error::Storage(format!(
                "chunk content digest mismatch for {}",
                chunk.id
            )));
        }
        let identity = format!(
            "{}\0{}\0{}\0{}",
            chunk.file_path, chunk.line_start, chunk.line_end, chunk.content_hash
        );
        let expected_id = blake3::hash(identity.as_bytes()).to_hex().to_string();
        if expected_id != chunk.id {
            return Err(Error::Storage(format!(
                "chunk identity mismatch for {}",
                chunk.id
            )));
        }
        if chunk_by_id.insert(chunk.id.as_str(), chunk).is_some() {
            return Err(Error::Storage(format!("duplicate chunk id {}", chunk.id)));
        }
        let vector = embeddings
            .get(&chunk.id)
            .ok_or_else(|| Error::Storage(format!("missing embedding for {}", chunk.id)))?;
        if vector.len() != manifest.embedding_dimensions
            || vector.iter().any(|value| !value.is_finite())
        {
            return Err(Error::Storage(format!(
                "invalid embedding for {}",
                chunk.id
            )));
        }
    }

    let mut file_paths = std::collections::HashSet::new();
    let mut referenced_chunks = std::collections::HashSet::new();
    for file in files {
        if file.path.is_empty() || !file_paths.insert(file.path.as_str()) {
            return Err(Error::Storage(format!(
                "invalid or duplicate file record {}",
                file.path
            )));
        }
        if !(is_hex_digest(&file.content_hash)
            || file.content_hash.is_empty() && file.chunk_ids.is_empty())
        {
            return Err(Error::Storage(format!(
                "invalid file digest for {}",
                file.path
            )));
        }
        for id in &file.chunk_ids {
            if !referenced_chunks.insert(id.as_str()) {
                return Err(Error::Storage(format!(
                    "chunk {id} is referenced by more than one file record"
                )));
            }
            let chunk = chunk_by_id.get(id.as_str()).ok_or_else(|| {
                Error::Storage(format!(
                    "file record {} references an unknown chunk",
                    file.path
                ))
            })?;
            if chunk.file_path != file.path || chunk.corpus != file.corpus {
                return Err(Error::Storage(format!(
                    "file/chunk ownership mismatch for {id}"
                )));
            }
        }
    }
    if referenced_chunks.len() != chunks.len() {
        return Err(Error::Storage(
            "one or more chunks are not owned by a file record".into(),
        ));
    }
    Ok(())
}

fn is_hex_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn validate_generation_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 128
        || id
            .chars()
            .any(|character| !(character.is_ascii_alphanumeric() || character == '-'))
    {
        return Err(Error::Storage("invalid generation id".into()));
    }
    Ok(())
}

pub(crate) fn source_digest(files: &[FileRecord]) -> String {
    let mut ordered = files
        .iter()
        .map(|file| format!("{}\0{}", file.path, file.content_hash))
        .collect::<Vec<_>>();
    ordered.sort();
    blake3::hash(ordered.join("\n").as_bytes())
        .to_hex()
        .to_string()
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let metadata = fs::symlink_metadata(path).at(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(Error::Storage(format!(
            "generation artifact is not a regular file: {}",
            path.display()
        )));
    }
    // Parse from a buffered reader: a full-corpus generation must not hold the
    // whole file body beside the parsed values (laptop budget, T126W1).
    let file = fs::File::open(path).at(path)?;
    serde_json::from_reader(std::io::BufReader::with_capacity(1 << 20, file)).map_err(Into::into)
}

fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<()> {
    // Stream to disk: same bytes as `to_vec`, without a second in-memory copy of
    // every chunk and vector at commit (laptop budget, T126W1).
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .at(path)?;
    let mut writer = std::io::BufWriter::with_capacity(1 << 20, file);
    serde_json::to_writer(&mut writer, value)?;
    writer.flush().at(path)?;
    let file = writer.into_inner().map_err(|e| e.into_error()).at(path)?;
    file.sync_all().at(path)
}

fn write_bytes(path: &Path, body: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .at(path)?;
    file.write_all(body).at(path)?;
    file.sync_all().at(path)
}

fn read_manifest_digest(directory: &Path) -> Result<String> {
    let path = directory.join("manifest.json");
    let meta = fs::symlink_metadata(&path).at(&path)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Error::Storage("unsafe manifest".into()));
    }
    Ok(blake3::hash(&fs::read(&path).at(&path)?)
        .to_hex()
        .to_string())
}

pub(crate) fn ensure_private_dir(path: &Path) -> Result<()> {
    // Do not traverse a substituted store parent on mutation.
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(Error::Storage(format!(
                    "unsafe directory {}",
                    ancestor.display()
                )))
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(Error::Io {
                    path: ancestor.to_owned(),
                    source,
                })
            }
        }
    }
    fs::create_dir_all(path).at(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).at(path)
}

fn directory_size(path: &Path) -> u64 {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return 0;
    };
    if metadata.file_type().is_symlink() {
        return 0;
    }
    if metadata.is_file() {
        return metadata.len();
    }
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .filter_map(std::result::Result::ok)
        .map(|entry| directory_size(&entry.path()))
        .sum()
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod streamed_json_tests {
    use super::*;

    // T126W1: the streamed writer and buffered reader must keep generation bytes and values exact.
    #[test]
    fn streamed_write_matches_to_vec_and_reads_back_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let mut embeddings: BTreeMap<String, Vec<f32>> = BTreeMap::new();
        for i in 0..3000_u32 {
            let v = (0..1024_u32)
                .map(|j| ((i * 1024 + j) as f32 * 0.618_034).sin() / 32.0)
                .collect::<Vec<f32>>();
            embeddings.insert(format!("chunk-{i:06}"), v);
        }
        let path = dir.path().join("embeddings.json");
        write_json(&path, &embeddings).unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            serde_json::to_vec(&embeddings).unwrap()
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let back: BTreeMap<String, Vec<f32>> = read_json(&path).unwrap();
        assert_eq!(back.len(), embeddings.len());
        for (id, v) in &embeddings {
            let w = &back[id];
            assert!(v.iter().zip(w).all(|(a, b)| a.to_bits() == b.to_bits()));
        }
        assert!(
            write_json(&path, &embeddings).is_err(),
            "create_new must refuse to overwrite"
        );
    }
}
