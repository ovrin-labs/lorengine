//! Opt-in SQLite measurement store. Production generation readers are unchanged.
//! Vectors are IEEE-754 f32 little-endian blobs, never JSON float arrays.
use crate::{
    error::IoContext,
    store::{Generation, GenerationManifest},
    types::{Chunk, FileRecord},
    Error, Result,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    time::Instant,
};

fn sql(error: rusqlite::Error) -> Error {
    Error::Storage(format!("light store: {error}"))
}

pub fn encode_vector(vector: &[f32], dimensions: usize) -> Result<Vec<u8>> {
    if dimensions == 0 || vector.len() != dimensions || vector.iter().any(|v| !v.is_finite()) {
        return Err(Error::Storage("invalid compact vector shape/value".into()));
    }
    Ok(vector.iter().flat_map(|v| v.to_le_bytes()).collect())
}
pub fn decode_vector(bytes: &[u8], dimensions: usize, format: &str) -> Result<Vec<f32>> {
    if format != "f32-le-v1" || dimensions == 0 || dimensions.checked_mul(4) != Some(bytes.len()) {
        return Err(Error::Storage(
            "invalid compact vector format/length".into(),
        ));
    }
    let vector: Vec<f32> = bytes
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    if vector.iter().any(|v| !v.is_finite()) {
        return Err(Error::Storage("invalid compact vector shape/value".into()));
    }
    Ok(vector)
}

/// Materialized snapshot shared with generation readers.
pub type LightSnapshot = (
    GenerationManifest,
    Vec<FileRecord>,
    Vec<Chunk>,
    BTreeMap<String, Vec<f32>>,
);

pub struct LightStore {
    pub(crate) caller_identity: crate::source_readers::CallerIdentity,
    pub(crate) connection: Connection,
}
/// A publish carries the query assets with it, in its own transaction: a reader sees the
/// previous generation or this one, both queryable, never a generation without its assets.
/// A store without assets, or one whose embedder changed, is prepared after the pass as before.
fn advance_query_assets(
    tx: &rusqlite::Transaction<'_>,
    chunks: &[Chunk],
    embeddings: &BTreeMap<String, Vec<f32>>,
    template: &GenerationManifest,
) -> Result<()> {
    let prepared: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='query_info')",
            [],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if !prepared {
        return Ok(());
    }
    let Some((old, medians)) = tx
        .query_row(
            "SELECT manifest,medians FROM query_info WHERE singleton=1",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(sql)?
    else {
        return Ok(());
    };
    let Ok(old) = serde_json::from_str::<GenerationManifest>(&old) else {
        return Ok(());
    };
    let medians: Vec<f32> = serde_json::from_str(&medians)?;
    if old.model_identity != template.model_identity
        || old.embedding_reuse_identity != template.embedding_reuse_identity
        || medians.len() < 32
    {
        return Ok(());
    }
    let mut insert = tx
        .prepare("INSERT OR REPLACE INTO query_buckets VALUES(?1,?2,?3)")
        .map_err(sql)?;
    for chunk in chunks {
        let Some(v) = embeddings.get(&chunk.id).filter(|v| !v.is_empty()) else {
            continue;
        };
        for band in 0..4 {
            insert
                .execute(params![
                    band as i64,
                    crate::prepared_query::bucket(v, &medians, band) as i64,
                    chunk.id
                ])
                .map_err(sql)?;
        }
    }
    let mut m = template.clone();
    m.policy_census = None;
    m.omissions.clear();
    tx.execute(
        "UPDATE query_info SET manifest=?1 WHERE singleton=1",
        [serde_json::to_string(&m)?],
    )
    .map_err(sql)?;
    Ok(())
}

impl LightStore {
    /// Opens an already prepared regular store without creating it, changing permissions,
    /// indexing or loading vectors. The caller supplies a shared lookup deadline.
    pub fn open_read_only(path: &Path, deadline: Instant) -> Result<Self> {
        let m = fs::symlink_metadata(path).at(path)?;
        if !m.is_file() || m.file_type().is_symlink() {
            return Err(Error::Storage("unsafe read-only database path".into()));
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
            | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let mut connection = Connection::open_with_flags(path, flags).map_err(sql)?;
        // A reader waits while an update writes (up to its own deadline, at most five seconds):
        // a store being updated is slow, never unreadable.
        connection
            .busy_timeout(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(std::time::Duration::from_secs(5)),
            )
            .map_err(sql)?;
        connection
            .progress_handler(100, Some(move || Instant::now() >= deadline))
            .map_err(sql)?;
        connection
            .execute_batch("PRAGMA query_only=ON; PRAGMA temp_store=MEMORY; BEGIN DEFERRED;")
            .map_err(sql)?;
        Ok(Self {
            connection,
            caller_identity: crate::source_readers::CallerIdentity::Own,
        })
    }

    /// Creates a private file or opens an existing store; refuses symlinks/non-files.
    pub fn open(path: &Path) -> Result<Self> {
        if path.exists() || fs::symlink_metadata(path).is_ok() {
            let m = fs::symlink_metadata(path).at(path)?;
            if !m.is_file() || m.file_type().is_symlink() {
                return Err(Error::Storage("unsafe database path".into()));
            }
        } else {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .at(path)?;
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).at(path)?;
        let connection = Connection::open(path).map_err(sql)?;
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(sql)?;
        // A writer takes the lock that shuts readers out only when it commits or spills its
        // cache; a checkpoint's batches fit in this cache (today's setting: 256 MiB), so readers
        // wait milliseconds, not the length of the pass.
        connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=DELETE; PRAGMA cache_size=-262144;
        CREATE TABLE IF NOT EXISTS store_info (singleton INTEGER PRIMARY KEY CHECK(singleton=1), version INTEGER NOT NULL CHECK(version=1), manifest TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS query_revision(singleton INTEGER PRIMARY KEY,generation TEXT NOT NULL);
        INSERT OR IGNORE INTO query_revision SELECT 1,json_extract(manifest,'$.generation_id') FROM store_info WHERE singleton=1;
        CREATE TRIGGER IF NOT EXISTS query_revision_insert AFTER INSERT ON store_info BEGIN INSERT INTO query_revision VALUES(1,json_extract(new.manifest,'$.generation_id')) ON CONFLICT(singleton) DO UPDATE SET generation=excluded.generation; END;
        CREATE TRIGGER IF NOT EXISTS query_revision_update AFTER UPDATE ON store_info BEGIN INSERT INTO query_revision VALUES(1,json_extract(new.manifest,'$.generation_id')) ON CONFLICT(singleton) DO UPDATE SET generation=excluded.generation; END;
        CREATE TABLE IF NOT EXISTS update_stats (path TEXT PRIMARY KEY, fingerprint TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS files (path TEXT PRIMARY KEY, metadata TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS chunks (id TEXT NOT NULL UNIQUE, content_hash TEXT NOT NULL, file_path TEXT NOT NULL REFERENCES files(path), content TEXT NOT NULL, metadata TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS vectors (chunk_id TEXT PRIMARY KEY REFERENCES chunks(id) ON DELETE CASCADE, dimensions INTEGER NOT NULL CHECK(dimensions>0), format TEXT NOT NULL CHECK(format='f32-le-v1'), data BLOB NOT NULL CHECK(length(data)=4*dimensions));
        CREATE INDEX IF NOT EXISTS chunks_file ON chunks(file_path);
        CREATE INDEX IF NOT EXISTS chunks_content ON chunks(content_hash);
        CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(content, content='chunks', content_rowid='rowid');
        CREATE TRIGGER IF NOT EXISTS chunks_ai AFTER INSERT ON chunks BEGIN INSERT INTO chunks_fts(rowid,content) VALUES(new.rowid,new.content); END;
        CREATE TRIGGER IF NOT EXISTS chunks_ad AFTER DELETE ON chunks BEGIN INSERT INTO chunks_fts(chunks_fts,rowid,content) VALUES('delete',old.rowid,old.content); END;
        CREATE TRIGGER IF NOT EXISTS chunks_au AFTER UPDATE ON chunks BEGIN INSERT INTO chunks_fts(chunks_fts,rowid,content) VALUES('delete',old.rowid,old.content); INSERT INTO chunks_fts(rowid,content) VALUES(new.rowid,new.content); END;").map_err(sql)?;
        let buckets:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='query_buckets')",[],|r|r.get(0)).map_err(sql)?;
        if buckets {
            connection
                .execute_batch(
                    "CREATE INDEX IF NOT EXISTS query_bucket_chunk ON query_buckets(chunk_id);",
                )
                .map_err(sql)?;
        }
        Ok(Self {
            connection,
            caller_identity: crate::source_readers::CallerIdentity::Own,
        })
    }
    /// All snapshot rows and activation metadata are committed together. Repeated IDs
    /// update their row in place, retaining the native content-addressed identity.
    pub fn replace(
        &mut self,
        manifest: &GenerationManifest,
        files: &[FileRecord],
        chunks: &[Chunk],
        embeddings: &BTreeMap<String, Vec<f32>>,
    ) -> Result<()> {
        if manifest.format_version != 1 || manifest.generation_id.is_empty() {
            return Err(Error::Storage(
                "unsupported generation format/identity".into(),
            ));
        }
        crate::store::validate_generation(manifest, files, chunks, embeddings)?;
        if embeddings.len() != chunks.len() {
            return Err(Error::Storage("orphan embeddings".into()));
        }
        let tx = self.connection.transaction().map_err(sql)?;
        tx.execute_batch("CREATE TEMP TABLE incoming_ids(id TEXT PRIMARY KEY); CREATE TEMP TABLE incoming_paths(path TEXT PRIMARY KEY);").map_err(sql)?;
        for file in files {
            tx.execute("INSERT INTO incoming_paths VALUES(?1)", [&file.path])
                .map_err(sql)?;
            tx.execute("INSERT INTO files VALUES(?1,?2) ON CONFLICT(path) DO UPDATE SET metadata=excluded.metadata", params![file.path,serde_json::to_string(file)?]).map_err(sql)?;
        }
        for chunk in chunks {
            tx.execute("INSERT INTO incoming_ids VALUES(?1)", [&chunk.id])
                .map_err(sql)?;
            let mut metadata = chunk.clone();
            metadata.content.clear();
            tx.execute("INSERT INTO chunks(id,content_hash,file_path,content,metadata) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(id) DO UPDATE SET content_hash=excluded.content_hash,file_path=excluded.file_path,content=excluded.content,metadata=excluded.metadata",params![chunk.id,chunk.content_hash,chunk.file_path,chunk.content,serde_json::to_string(&metadata)?]).map_err(sql)?;
            let data = encode_vector(&embeddings[&chunk.id], manifest.embedding_dimensions)?;
            tx.execute("INSERT INTO vectors VALUES(?1,?2,'f32-le-v1',?3) ON CONFLICT(chunk_id) DO UPDATE SET dimensions=excluded.dimensions,format=excluded.format,data=excluded.data",params![chunk.id,manifest.embedding_dimensions as i64,data]).map_err(sql)?;
        }
        tx.execute_batch("DELETE FROM chunks WHERE id NOT IN (SELECT id FROM incoming_ids); DELETE FROM files WHERE path NOT IN (SELECT path FROM incoming_paths); DROP TABLE incoming_ids; DROP TABLE incoming_paths;").map_err(sql)?;
        tx.execute("INSERT INTO store_info VALUES(1,1,?1) ON CONFLICT(singleton) DO UPDATE SET manifest=excluded.manifest",[serde_json::to_string(manifest)?]).map_err(sql)?;
        tx.commit().map_err(sql)
    }
    /// Replace every file and chunk under `scope` (a project-relative file or directory;
    /// empty means all) with the given rows, in one transaction. Rows outside the scope are
    /// neither read nor rewritten. Counts and source digest are recomputed from the stored
    /// rows; `template` supplies the new generation's identity and model metadata.
    pub fn apply_delta(
        &mut self,
        scope: &str,
        files: &[FileRecord],
        chunks: &[Chunk],
        embeddings: &BTreeMap<String, Vec<f32>>,
        template: GenerationManifest,
    ) -> Result<GenerationManifest> {
        self.apply_delta_scopes(&[scope], files, chunks, embeddings, template)
    }
    /// As `apply_delta`, for several scopes in the same transaction (a build checkpoint, or
    /// the final removal of files that no longer exist).
    pub fn apply_delta_scopes(
        &mut self,
        scopes: &[&str],
        files: &[FileRecord],
        chunks: &[Chunk],
        embeddings: &BTreeMap<String, Vec<f32>>,
        mut template: GenerationManifest,
    ) -> Result<GenerationManifest> {
        let scopes = scopes
            .iter()
            .map(|s| s.trim_start_matches("./").trim_end_matches('/'))
            .collect::<Vec<_>>();
        let scope_set = scopes
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>();
        let inside = |path: &str| {
            scope_set.contains("")
                || scope_set.contains(path)
                || path
                    .match_indices('/')
                    .any(|(end, _)| scope_set.contains(&path[..end]))
        };
        if files.iter().any(|f| !inside(&f.path)) {
            return Err(Error::Storage("delta file outside its scope".into()));
        }
        if template.format_version != 1 || template.generation_id.is_empty() {
            return Err(Error::Storage(
                "unsupported generation format/identity".into(),
            ));
        }
        let subset = GenerationManifest {
            file_count: files.len() as u64,
            chunk_count: chunks.len() as u64,
            embedding_count: embeddings.len() as u64,
            source_digest: crate::store::source_digest(files),
            ..template.clone()
        };
        crate::store::validate_generation(&subset, files, chunks, embeddings)?;
        let tx = self.connection.transaction().map_err(sql)?;
        for scope in &scopes {
            if scope.is_empty() {
                tx.execute_batch("DELETE FROM chunks; DELETE FROM files;")
                    .map_err(sql)?;
            } else {
                // A subtree occupies the binary range [scope + '/', scope + '0').
                // Both equality and range use indexes; wildcard characters stay literal.
                let lower = format!("{scope}/");
                let upper = format!("{scope}0");
                tx.execute(
                    "DELETE FROM chunks WHERE file_path=?1 OR (file_path>=?2 AND file_path<?3)",
                    params![scope, lower, upper],
                )
                .map_err(sql)?;
                tx.execute(
                    "DELETE FROM files WHERE path=?1 OR (path>=?2 AND path<?3)",
                    params![scope, lower, upper],
                )
                .map_err(sql)?;
            }
        }
        for file in files {
            tx.execute(
                "INSERT INTO files VALUES(?1,?2)",
                params![file.path, serde_json::to_string(file)?],
            )
            .map_err(sql)?;
        }
        for chunk in chunks {
            let mut metadata = chunk.clone();
            metadata.content.clear();
            tx.execute("INSERT INTO chunks(id,content_hash,file_path,content,metadata) VALUES(?1,?2,?3,?4,?5)", params![chunk.id,chunk.content_hash,chunk.file_path,chunk.content,serde_json::to_string(&metadata)?]).map_err(sql)?;
            let data = encode_vector(&embeddings[&chunk.id], template.embedding_dimensions)?;
            tx.execute(
                "INSERT INTO vectors VALUES(?1,?2,'f32-le-v1',?3)",
                params![chunk.id, template.embedding_dimensions as i64, data],
            )
            .map_err(sql)?;
        }
        let count = |table: &str| -> Result<u64> {
            tx.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
                r.get::<_, i64>(0)
            })
            .map(|n| n as u64)
            .map_err(sql)
        };
        template.file_count = count("files")?;
        template.chunk_count = count("chunks")?;
        template.embedding_count = count("vectors")?;
        let wrong_dims: i64 = tx
            .query_row(
                "SELECT count(*) FROM vectors WHERE dimensions<>?1",
                [template.embedding_dimensions as i64],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if wrong_dims != 0 {
            return Err(Error::Storage(
                "stored vectors differ from the delta's dimensions".into(),
            ));
        }
        let mut ordered = {
            let mut statement = tx
                .prepare("SELECT path, json_extract(metadata,'$.content_hash') FROM files")
                .map_err(sql)?;
            let rows = statement
                .query_map([], |r| {
                    Ok(format!(
                        "{}\0{}",
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?
                    ))
                })
                .map_err(sql)?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(sql)?
        };
        ordered.sort();
        template.source_digest = blake3::hash(ordered.join("\n").as_bytes())
            .to_hex()
            .to_string();
        advance_query_assets(&tx, chunks, embeddings, &template)?;
        tx.execute("INSERT INTO store_info VALUES(1,1,?1) ON CONFLICT(singleton) DO UPDATE SET manifest=excluded.manifest",[serde_json::to_string(&template)?]).map_err(sql)?;
        tx.commit().map_err(sql)?;
        Ok(template)
    }
    pub(crate) fn stat_fingerprints(&self) -> Result<BTreeMap<String, String>> {
        let mut s = self
            .connection
            .prepare("SELECT path,fingerprint FROM update_stats")
            .map_err(sql)?;
        let rows = s
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(sql)?;
        rows.collect::<std::result::Result<BTreeMap<_, _>, _>>()
            .map_err(sql)
    }
    pub(crate) fn save_stat_fingerprints(&self, values: &[(String, String)]) -> Result<()> {
        let tx = self.connection.unchecked_transaction().map_err(sql)?;
        for (path, stamp) in values {
            tx.execute("INSERT INTO update_stats VALUES(?1,?2) ON CONFLICT(path) DO UPDATE SET fingerprint=excluded.fingerprint", params![path,stamp]).map_err(sql)?;
        }
        tx.execute(
            "DELETE FROM update_stats WHERE path NOT IN (SELECT path FROM files)",
            [],
        )
        .map_err(sql)?;
        tx.commit().map_err(sql)
    }
    pub(crate) fn set_manifest(&self, manifest: &GenerationManifest) -> Result<()> {
        let changed = self.connection.execute(
            "UPDATE store_info SET manifest=?1 WHERE singleton=1 AND json_extract(manifest,'$.generation_id')=?2",
            params![serde_json::to_string(manifest)?,manifest.generation_id],
        ).map_err(sql)?;
        if changed != 1 {
            return Err(Error::MutationBusy);
        }
        Ok(())
    }
    /// Reuse content vectors across path changes without loading the whole corpus.
    pub(crate) fn content_vectors(&self, chunks: &[Chunk]) -> Result<BTreeMap<String, Vec<f32>>> {
        let mut stmt = self.connection.prepare("SELECT v.data,v.dimensions,v.format FROM chunks c JOIN vectors v ON v.chunk_id=c.id WHERE c.content_hash=?1 LIMIT 1").map_err(sql)?;
        let mut out = BTreeMap::new();
        for c in chunks {
            let row: Option<(Vec<u8>, usize, String)> = stmt
                .query_row([&c.content_hash], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()
                .map_err(sql)?;
            if let Some((data, dims, format)) = row {
                out.insert(c.id.clone(), decode_vector(&data, dims, &format)?);
            }
        }
        Ok(out)
    }
    pub fn file_paths(&self) -> Result<Vec<String>> {
        let mut statement = self
            .connection
            .prepare("SELECT path FROM files ORDER BY path")
            .map_err(sql)?;
        let rows = statement.query_map([], |r| r.get(0)).map_err(sql)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(sql)
    }
    /// Stored vectors for the given chunk ids; absent ids are simply missing from the map.
    pub fn vectors_for(&self, ids: &[&str]) -> Result<BTreeMap<String, Vec<f32>>> {
        let mut statement = self
            .connection
            .prepare("SELECT data,dimensions,format FROM vectors WHERE chunk_id=?1")
            .map_err(sql)?;
        let mut out = BTreeMap::new();
        for id in ids {
            let row: Option<(Vec<u8>, usize, String)> = statement
                .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()
                .map_err(sql)?;
            if let Some((data, dims, format)) = row {
                out.insert((*id).to_owned(), decode_vector(&data, dims, &format)?);
            }
        }
        Ok(out)
    }
    /// Materialize the whole stored generation (the engine's query path reads this shape).
    pub fn load_all(&self) -> Result<LightSnapshot> {
        let manifest = self
            .manifest()?
            .ok_or_else(|| Error::Storage("light store holds no generation".into()))?;
        let files = self.files()?;
        let mut statement = self.connection.prepare("SELECT c.metadata,c.content,v.data,v.dimensions,v.format,c.id FROM chunks c JOIN vectors v ON v.chunk_id=c.id").map_err(sql)?;
        let rows = statement
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, usize>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .map_err(sql)?;
        let mut chunks = Vec::new();
        let mut embeddings = BTreeMap::new();
        for row in rows {
            let (metadata, content, data, dims, format, id) = row.map_err(sql)?;
            let mut chunk: Chunk = serde_json::from_str(&metadata)?;
            chunk.content = content;
            embeddings.insert(id, decode_vector(&data, dims, &format)?);
            chunks.push(chunk);
        }
        chunks.sort_by(|l, r| {
            l.file_path
                .cmp(&r.file_path)
                .then_with(|| l.line_start.cmp(&r.line_start))
        });
        Ok((manifest, files, chunks, embeddings))
    }
    pub fn migrate(&mut self, generation: &Generation) -> Result<()> {
        self.replace(
            &generation.manifest,
            &generation.files,
            &generation.chunks,
            &generation.embeddings,
        )
    }
    /// Bind all subsequent chunk/lexical/dense reads to the core's resolved caller.
    pub fn for_caller(mut self, identity: crate::source_readers::CallerIdentity) -> Self {
        self.caller_identity = identity;
        self
    }
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        let guard = crate::source_readers::chunk_sql(self.caller_identity, "c");
        let mut statement = self.connection.prepare(&format!("SELECT c.id FROM chunks_fts JOIN chunks c ON c.rowid=chunks_fts.rowid WHERE chunks_fts MATCH ?1 AND {guard} ORDER BY rank LIMIT ?2")).map_err(sql)?;
        let rows = statement
            .query_map(params![query, limit as i64], |row| row.get(0))
            .map_err(sql)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(sql)
    }
    pub fn chunk(&self, id: &str) -> Result<Option<Chunk>> {
        let row: Option<(String, String)> = self
            .connection
            .prepare_cached("SELECT metadata,content FROM chunks WHERE id=?1")
            .map_err(sql)?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(sql)?;
        row.map(|(metadata, content)| {
            let mut c: Chunk = serde_json::from_str(&metadata)?;
            c.content = content;
            Ok(c)
        })
        .transpose()
        .map(|chunk: Option<Chunk>| {
            chunk.filter(|c| crate::source_readers::chunk_allowed(self.caller_identity, c))
        })
    }
    pub fn vector(&self, id: &str) -> Result<Option<Vec<f32>>> {
        let row: Option<(Vec<u8>, usize, String)> = self
            .connection
            .prepare_cached("SELECT data,dimensions,format FROM vectors WHERE chunk_id=?1")
            .map_err(sql)?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()
            .map_err(sql)?;
        row.map(|(data, dims, format)| decode_vector(&data, dims, &format))
            .transpose()
    }
    pub fn manifest(&self) -> Result<Option<GenerationManifest>> {
        let row: Option<String> = self
            .connection
            .query_row(
                "SELECT manifest FROM store_info WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)?;
        row.map(|s| serde_json::from_str(&s).map_err(Error::from))
            .transpose()
    }
    pub fn files(&self) -> Result<Vec<FileRecord>> {
        let mut statement = self
            .connection
            .prepare("SELECT metadata FROM files ORDER BY path")
            .map_err(sql)?;
        let rows = statement
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(sql)?;
        rows.map(|s| serde_json::from_str(&s.map_err(sql)?).map_err(Error::from))
            .collect()
    }
}

#[derive(Serialize)]
pub struct Measurements {
    pub database_bytes: u64,
    pub build_elapsed_ms: f64,
    pub first_lookup_ms: f64,
    pub steady_lookup_ms: Vec<f64>,
    pub files: u64,
    pub chunks: u64,
    pub dimensions: usize,
    pub lookup_count: usize,
    pub hit_count: usize,
    pub lookup_kind: &'static str,
    pub cache_condition: &'static str,
}
/// Measures storage build only (no embedding). First lookup includes reopening,
/// but does not claim to flush the operating system's page cache.
pub fn measure(
    generation: &Generation,
    database: &Path,
    query: &str,
    repeats: usize,
) -> Result<Measurements> {
    if repeats == 0 || repeats > 10000 || fs::symlink_metadata(database).is_ok() {
        return Err(Error::InvalidInput(
            "measurement requires a fresh destination and 1..10000 repeats".into(),
        ));
    }
    let start = Instant::now();
    let mut store = LightStore::open(database)?;
    store.migrate(generation)?;
    drop(store);
    let build_elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let start = Instant::now();
    let store = LightStore::open(database)?;
    let hits = store.search(query, 10)?;
    let first_lookup_ms = start.elapsed().as_secs_f64() * 1000.0;
    let mut steady_lookup_ms = Vec::new();
    for _ in 0..repeats {
        let start = Instant::now();
        store.search(query, 10)?;
        steady_lookup_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    drop(store);
    Ok(Measurements {
        database_bytes: fs::metadata(database).at(database)?.len(),
        build_elapsed_ms,
        first_lookup_ms,
        steady_lookup_ms,
        files: generation.manifest.file_count,
        chunks: generation.manifest.chunk_count,
        dimensions: generation.manifest.embedding_dimensions,
        lookup_count: repeats + 1,
        hit_count: hits.len(),
        lookup_kind: "sqlite-fts5-only",
        cache_condition: "connection reopened; OS cache not flushed",
    })
}

/// Scalar facts shared by the observational CLI and native terminal view.
#[derive(Debug, Serialize)]
pub struct GovernedView {
    pub facts: BTreeMap<String, String>,
}
impl GovernedView {
    pub fn read(settings: &crate::instant_hooks::HookSettings, prompt: &str) -> Self {
        use crate::{instant_hooks, policy_v2};
        use serde_json::{json, Value};
        fn flatten(key: &str, value: &Value, facts: &mut BTreeMap<String, String>) {
            match value {
                Value::Object(map) if !map.is_empty() => {
                    for (name, value) in map {
                        flatten(&format!("{key}.{name}"), value, facts);
                    }
                }
                Value::Array(values) if !values.is_empty() => {
                    for (i, value) in values.iter().enumerate() {
                        flatten(&format!("{key}[{i}]"), value, facts);
                    }
                }
                _ => {
                    facts.insert(key.into(), value.to_string());
                }
            }
        }
        let mut facts = BTreeMap::new();
        facts.insert("enabled".into(), settings.enabled.to_string());
        if !settings.enabled {
            return Self { facts };
        }
        let own = settings.private_eligible();
        facts.insert(
            "caller.role".into(),
            serde_json::to_string(&settings.role).unwrap_or_default(),
        );
        facts.insert(
            "caller.eligible_scopes".into(),
            if own { "working,private" } else { "working" }.into(),
        );
        flatten(
            "policy",
            &serde_json::to_value(policy_v2::policy()).expect("serializable policy"),
            &mut facts,
        );
        facts.insert(
            "policy.sha256".into(),
            json!(policy_v2::policy_sha256()).to_string(),
        );
        for (i, line) in policy_v2::page().lines().enumerate() {
            facts.insert(format!("policy_page[{i:03}]"), line.into());
        }
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        for (side, config, direct) in [
            (
                "working",
                settings.working_settings.as_ref(),
                settings.working.as_ref(),
            ),
            (
                "private",
                if own {
                    settings.private_settings.as_ref()
                } else {
                    None
                },
                if own { settings.private.as_ref() } else { None },
            ),
        ] {
            if side == "private" && !own {
                continue;
            }
            let key = format!("store.{side}");
            if config.is_none() && direct.is_none() {
                facts.insert(format!("{key}.state"), "unconfigured".into());
                continue;
            }
            let result = (|| -> Result<()> {
                let path = instant_hooks::store_path(config, direct)
                    .ok_or_else(|| Error::Config("invalid scope settings".into()))?;
                let store = LightStore::open_read_only(&path, deadline)?;
                let manifest = store.manifest()?;
                let Some(manifest) = manifest else {
                    facts.insert(format!("{key}.state"), "metadata unavailable".into());
                    for table in ["files", "chunks", "vectors"] {
                        facts.insert(format!("{key}.counts.{table}"), "unknown".into());
                    }
                    return Ok(());
                };
                facts.insert(
                    format!("{key}.state"),
                    if manifest.file_count == 0 && manifest.chunk_count == 0 {
                        "empty"
                    } else {
                        "populated"
                    }
                    .into(),
                );
                flatten(
                    &format!("{key}.manifest"),
                    &serde_json::to_value(&manifest)?,
                    &mut facts,
                );
                for table in ["files", "chunks", "vectors"] {
                    let count: u64 = store
                        .connection
                        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                            row.get(0)
                        })
                        .map_err(sql)?;
                    let recorded = match table {
                        "files" => manifest.file_count,
                        "chunks" => manifest.chunk_count,
                        _ => manifest.embedding_count,
                    };
                    if count != recorded {
                        return Err(Error::Storage("recorded/actual count mismatch".into()));
                    }
                    facts.insert(format!("{key}.counts.{table}"), count.to_string());
                }
                // Display recorded metadata, including unknown/empty fields, without inventing provenance.
                let mut statement = store
                    .connection
                    .prepare("SELECT path, metadata FROM files ORDER BY path")
                    .map_err(sql)?;
                let rows = statement
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(sql)?;
                for (i, row) in rows.enumerate() {
                    let (path, metadata) = row.map_err(sql)?;
                    flatten(&format!("{key}.files[{i}].path"), &json!(path), &mut facts);
                    flatten(
                        &format!("{key}.files[{i}].metadata"),
                        &serde_json::from_str::<Value>(&metadata)?,
                        &mut facts,
                    );
                }
                Ok(())
            })();
            if let Err(error) = result {
                facts.retain(|k, _| !k.starts_with(&format!("{key}.")));
                facts.insert(format!("{key}.state"), "error".into());
                facts.insert(format!("{key}.error"), error.public_class().into());
            }
        }
        let event = json!({"hook_event_name":"UserPromptSubmit", "prompt":prompt});
        let response = instant_hooks::respond(
            "codex",
            &serde_json::to_vec(&event).expect("serializable event"),
            settings,
        );
        if let Some(context) = response
            .pointer("/hookSpecificOutput/additionalContext")
            .and_then(Value::as_str)
        {
            if let Some((_, entries)) = context.split_once('\n') {
                if let Ok(value) = serde_json::from_str::<Value>(entries) {
                    flatten("recall.entries", &value, &mut facts);
                }
            }
            facts.insert("recall.state".into(), "hits".into());
        } else {
            facts.insert(
                "recall.state".into(),
                "no-context (empty, unavailable or deadline)".into(),
            );
        }
        Self { facts }
    }
    pub fn lines(&self) -> Vec<String> {
        self.facts
            .iter()
            .map(|(key, value)| format!("{key} = {value}"))
            .collect()
    }
}

#[cfg(test)]
mod t120_tests {
    use super::*;
    use crate::instant_hooks::HookSettings;
    fn settings() -> HookSettings {
        HookSettings {
            enabled: true,
            role: "worker".into(),
            qream_task: false,
            native_worker: false,
            working_settings: None,
            private_settings: None,
            working: None,
            private: Some("/must-not-read".into()),
        }
    }
    #[test]
    fn t120_private_eligibility_and_off_are_fail_closed() {
        let mut s = settings();
        let worker = GovernedView::read(&s, "nebula");
        assert_eq!(worker.facts["caller.eligible_scopes"], "working");
        assert!(!worker.facts.keys().any(|k| k.starts_with("store.private")));
        s.role = "operator-session".into();
        assert!(s.private_eligible());
        s.native_worker = true;
        assert!(!s.private_eligible());
        s.native_worker = false;
        s.qream_task = true;
        assert!(!s.private_eligible());
        s.enabled = false;
        assert_eq!(
            GovernedView::read(&s, "nebula").facts,
            BTreeMap::from([("enabled".into(), "false".into())])
        );
    }
    #[test]
    fn t120w1_manifest_states_and_unknown_counts() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a.md"), "nebula orchard").unwrap();
        let mut config = crate::config::Config::default();
        config.embedding.backend = crate::config::EmbeddingBackendKind::Hashing;
        config.indexing.store = "light".into();
        let engine = crate::engine::Engine::open(&source, config).unwrap();
        engine.sync().unwrap();
        fs::copy(
            source.join(".lorengine/index/light.sqlite"),
            root.join("working.sqlite"),
        )
        .unwrap();
        let mut empty = LightStore::open(&root.join("empty.sqlite")).unwrap();
        let mut manifest = engine.generation_info().unwrap().unwrap();
        manifest.file_count = 0;
        manifest.chunk_count = 0;
        manifest.embedding_count = 0;
        manifest.source_digest = crate::store::source_digest(&[]);
        empty
            .replace(&manifest, &[], &[], &BTreeMap::new())
            .unwrap();
        LightStore::open(&root.join("lexical-working.sqlite")).unwrap();
        for (file, state) in [
            ("working.sqlite", "populated"),
            ("empty.sqlite", "empty"),
            ("lexical-working.sqlite", "metadata unavailable"),
        ] {
            let mut s = settings();
            s.working = Some(root.join(file));
            let view = GovernedView::read(&s, "nebula orchard");
            assert_eq!(view.facts["store.working.state"], state);
            assert_eq!(
                view.facts["store.working.counts.chunks"],
                match state {
                    "populated" => "1",
                    "empty" => "0",
                    _ => "unknown",
                }
            );
        }
    }
    #[test]
    fn t120_unknown_and_errors_do_not_become_zero_counts() {
        let mut s = settings();
        let unknown = GovernedView::read(&s, "");
        assert_eq!(unknown.facts["store.working.state"], "unconfigured");
        assert!(!unknown.facts.keys().any(|k| k.contains("counts")));
        s.working = Some("/missing-t120-synthetic-store".into());
        let error = GovernedView::read(&s, "");
        assert_eq!(error.facts["store.working.state"], "error");
        assert!(!error.facts.keys().any(|k| k.contains("counts")));
        assert!(error.facts.contains_key("policy.rules[0].reason"));
    }
}
