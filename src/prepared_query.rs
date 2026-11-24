//! Checkpoint-built query assets. No query writes, resident process, or model server.
use crate::{
    chunking::code_terms,
    embedder::{EmbedRole, Embedder, HashingEmbedder, StaticEmbedder},
    light_store::{decode_vector, LightStore},
    store::{Generation, Store},
    types::PlaneHit,
    Error, Result,
};
use rusqlite::{params, OptionalExtension};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
/// How code names are derived; raising it rebuilds every row at the next checkpoint.
const CODE_TERMS_VERSION: i64 = 1;

/// A code passage found by its names, with the names it was found by.
#[derive(Debug, Clone)]
pub struct CodeHit {
    pub id: String,
    /// The passage's file, as the index records it.
    pub path: String,
    /// Full-text rank (lower is better).
    pub rank: f64,
    /// The names it was found by: path, description and declared names; `code_terms_of`
    /// reads the rest.
    pub terms: code_terms::CodeTerms,
    row: i64,
}

fn sql(e: rusqlite::Error) -> Error {
    Error::Storage(format!("query assets: {e}"))
}
pub(crate) fn bucket(v: &[f32], medians: &[f32], band: usize) -> usize {
    (0..8).fold(0, |bits, i| {
        bits | (usize::from(v[(band * 8 + i) * 7 % v.len()] >= medians[band * 8 + i]) << i)
    })
}
impl LightStore {
    /// Publish a compact identity and searchable vector buckets at the checkpoint.
    pub fn prepare_query(&self, embedder: &dyn Embedder) -> Result<()> {
        let Some(mut m) = self.manifest()? else {
            return Ok(());
        };
        let c = &self.connection;
        self.sync_code_terms()?;
        c.execute_batch("CREATE VIRTUAL TABLE IF NOT EXISTS query_terms USING fts5vocab(chunks_fts,'row'); CREATE TABLE IF NOT EXISTS query_info(singleton INTEGER PRIMARY KEY,manifest TEXT NOT NULL,medians TEXT NOT NULL); CREATE TABLE IF NOT EXISTS query_buckets(band INTEGER NOT NULL,bucket INTEGER NOT NULL,chunk_id TEXT NOT NULL REFERENCES chunks(id) ON DELETE CASCADE,PRIMARY KEY(band,chunk_id)); CREATE INDEX IF NOT EXISTS query_bucket_lookup ON query_buckets(band,bucket); CREATE INDEX IF NOT EXISTS query_bucket_chunk ON query_buckets(chunk_id);").map_err(sql)?;
        embedder.prepare_query(c)?;
        let old: Option<(String, String)> = c
            .query_row(
                "SELECT manifest,medians FROM query_info WHERE singleton=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(sql)?;
        let same = old.as_ref().is_some_and(|(j, _)| {
            serde_json::from_str::<crate::store::GenerationManifest>(j).is_ok_and(|v| {
                v.model_identity == m.model_identity
                    && v.embedding_reuse_identity == m.embedding_reuse_identity
            })
        });
        if same
            && old.as_ref().is_some_and(|(j, _)| {
                serde_json::from_str::<crate::store::GenerationManifest>(j)
                    .is_ok_and(|v| v.generation_id == m.generation_id)
            })
        {
            // The publish already advanced the assets; only the generation's record (its
            // cost, written after the publish) is brought over.
            m.policy_census = None;
            m.omissions.clear();
            c.execute(
                "UPDATE query_info SET manifest=?1 WHERE singleton=1",
                [serde_json::to_string(&m)?],
            )
            .map_err(sql)?;
            return Ok(());
        }
        let medians: Vec<f32> = if same {
            serde_json::from_str(&old.expect("same identity").1)?
        } else {
            c.execute("DELETE FROM query_buckets", []).map_err(sql)?;
            let mut samples = vec![Vec::new(); 32];
            let mut st = c
                .prepare("SELECT data,dimensions,format FROM vectors LIMIT 2048")
                .map_err(sql)?;
            let mut rows = st.query([]).map_err(sql)?;
            while let Some(r) = rows.next().map_err(sql)? {
                let v = decode_vector(
                    &r.get::<_, Vec<u8>>(0).map_err(sql)?,
                    r.get(1).map_err(sql)?,
                    &r.get::<_, String>(2).map_err(sql)?,
                )?;
                for i in 0..32 {
                    samples[i].push(v[i * 7 % v.len()]);
                }
            }
            samples
                .into_iter()
                .map(|mut s| {
                    s.sort_by(f32::total_cmp);
                    s.get(s.len() / 2).copied().unwrap_or(0.0)
                })
                .collect()
        };
        let tx = c.unchecked_transaction().map_err(sql)?;
        {
            let mut st=tx.prepare("SELECT chunk_id,data,dimensions,format FROM vectors WHERE chunk_id NOT IN (SELECT chunk_id FROM query_buckets WHERE band=0)").map_err(sql)?;
            let mut rows = st.query([]).map_err(sql)?;
            let mut insert = tx
                .prepare("INSERT INTO query_buckets VALUES(?1,?2,?3)")
                .map_err(sql)?;
            while let Some(r) = rows.next().map_err(sql)? {
                let id: String = r.get(0).map_err(sql)?;
                let v = decode_vector(
                    &r.get::<_, Vec<u8>>(1).map_err(sql)?,
                    r.get(2).map_err(sql)?,
                    &r.get::<_, String>(3).map_err(sql)?,
                )?;
                for band in 0..4 {
                    insert
                        .execute(params![band as i64, bucket(&v, &medians, band) as i64, id])
                        .map_err(sql)?;
                }
            }
        }
        m.policy_census = None;
        m.omissions.clear();
        tx.execute(
            "INSERT OR REPLACE INTO query_info VALUES(1,?1,?2)",
            params![serde_json::to_string(&m)?, serde_json::to_string(&medians)?],
        )
        .map_err(sql)?;
        tx.commit().map_err(sql)
    }
    /// Bring the code names (`code_terms`) level with the code passages: rows of passages gone
    /// or changed leave, new code passages are read once. A change of how names are derived
    /// rebuilds the table.
    pub fn sync_code_terms(&self) -> Result<()> {
        let c = &self.connection;
        // Only a store of project files has code; the words stores hold sessions.
        let project: Option<i64> = c
            .query_row(
                "SELECT 1 FROM files WHERE json_extract(metadata,'$.corpus')='project' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)?;
        if project.is_none() {
            return Ok(());
        }
        c.execute_batch("CREATE VIRTUAL TABLE IF NOT EXISTS code_terms USING fts5(chunk UNINDEXED, head, symbols, prose, body, tokenize='porter unicode61'); CREATE TABLE IF NOT EXISTS code_terms_info(singleton INTEGER PRIMARY KEY, version INTEGER NOT NULL);").map_err(sql)?;
        let version: Option<i64> = c
            .query_row(
                "SELECT version FROM code_terms_info WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)?;
        let tx = c.unchecked_transaction().map_err(sql)?;
        if version != Some(CODE_TERMS_VERSION) {
            tx.execute("DELETE FROM code_terms", []).map_err(sql)?;
            tx.execute(
                "INSERT OR REPLACE INTO code_terms_info VALUES(1,?1)",
                [CODE_TERMS_VERSION],
            )
            .map_err(sql)?;
        }
        tx.execute("DELETE FROM code_terms WHERE NOT EXISTS (SELECT 1 FROM chunks c WHERE c.rowid=code_terms.rowid AND c.id=code_terms.chunk)", []).map_err(sql)?;
        {
            let mut fresh = tx.prepare("SELECT rowid,id,file_path,content FROM chunks WHERE json_extract(metadata,'$.chunk_type')='code' AND rowid NOT IN (SELECT rowid FROM code_terms)").map_err(sql)?;
            let mut first = tx.prepare_cached("SELECT content FROM chunks WHERE file_path=?1 ORDER BY CAST(json_extract(metadata,'$.line_start') AS INTEGER) LIMIT 1").map_err(sql)?;
            let mut insert = tx
                .prepare("INSERT INTO code_terms(rowid,chunk,head,symbols,prose,body) VALUES(?1,?2,?3,?4,?5,?6)")
                .map_err(sql)?;
            let mut descriptions: BTreeMap<String, String> = BTreeMap::new();
            let mut rows = fresh.query([]).map_err(sql)?;
            while let Some(r) = rows.next().map_err(sql)? {
                let (rowid, id, path, content): (i64, String, String, String) = (
                    r.get(0).map_err(sql)?,
                    r.get(1).map_err(sql)?,
                    r.get(2).map_err(sql)?,
                    r.get(3).map_err(sql)?,
                );
                if !descriptions.contains_key(&path) {
                    let top: String = first
                        .query_row([&path], |r| r.get(0))
                        .optional()
                        .map_err(sql)?
                        .unwrap_or_default();
                    descriptions.insert(path.clone(), code_terms::describe(&top));
                }
                let terms = code_terms::derive(&path, &content, &descriptions[&path]);
                insert
                    .execute(params![
                        rowid,
                        id,
                        terms.head,
                        terms.symbols,
                        terms.prose,
                        terms.body
                    ])
                    .map_err(sql)?;
            }
        }
        tx.commit().map_err(sql)
    }
    /// Code passages whose names hold any of `words`, best first: the path and description weigh
    /// most, then declared names, then comments, then the code's own identifiers (today's
    /// weights). Empty when the index predates code names.
    pub fn search_code(&self, words: &[String], limit: usize) -> Result<Vec<CodeHit>> {
        let query = words
            .iter()
            .map(|w| {
                w.chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect::<String>()
            })
            .filter(|w| !w.is_empty())
            .map(|w| format!("\"{w}\""))
            .collect::<Vec<_>>()
            .join(" OR ");
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let guard = crate::source_readers::chunk_sql(self.caller_identity, "c");
        let Ok(mut st) = self.connection.prepare(&format!("SELECT c.id,c.file_path,bm25(code_terms,0.0,10.0,3.0,2.0,1.0),t.head,t.symbols,t.rowid FROM code_terms t JOIN chunks c ON c.rowid=t.rowid AND c.id=t.chunk WHERE code_terms MATCH ?1 AND {guard} ORDER BY 3 LIMIT ?2")) else {
            return Ok(Vec::new());
        };
        let rows = st
            .query_map(params![query, limit as i64], |r| {
                Ok(CodeHit {
                    id: r.get(0)?,
                    path: r.get(1)?,
                    rank: r.get(2)?,
                    terms: code_terms::CodeTerms {
                        head: r.get(3)?,
                        symbols: r.get(4)?,
                        ..Default::default()
                    },
                    row: r.get(5)?,
                })
            })
            .map_err(sql)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(sql)
    }
    /// Code passages by the meaning of `prompt`: the checkpoint's vector buckets read for the
    /// question's vector (the index's own embedder, as the dense plane reads it), kept to passages
    /// with code names, best cosine first, at most `limit`. Empty when the index has no vectors,
    /// no buckets or no code names.
    pub fn code_by_meaning(
        &self,
        prompt: &str,
        limit: usize,
        deadline: Instant,
    ) -> Result<Vec<(CodeHit, f32)>> {
        let Ok(Some(m)) = self.query_manifest() else {
            return Ok(Vec::new());
        };
        if m.embedding_dimensions == 0 || m.embedding_dimensions > 4096 {
            return Ok(Vec::new());
        }
        let Ok(query) = query_vector(&self.connection, &m, prompt) else {
            return Ok(Vec::new());
        };
        let medians: Option<String> = self
            .connection
            .query_row(
                "SELECT medians FROM query_info WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None);
        let Some(medians) = medians else {
            return Ok(Vec::new());
        };
        let medians: Vec<f32> = serde_json::from_str(&medians)?;
        if medians.len() != 32 || medians.iter().any(|v| !v.is_finite()) {
            return Ok(Vec::new());
        }
        let guard = crate::source_readers::chunk_sql(self.caller_identity, "c");
        let Ok(mut st) = self.connection.prepare(&format!("SELECT c.id,c.file_path,t.head,t.symbols,t.rowid,v.data,v.dimensions,v.format FROM query_buckets b JOIN chunks c ON c.id=b.chunk_id JOIN code_terms t ON t.rowid=c.rowid AND t.chunk=c.id JOIN vectors v ON v.chunk_id=c.id WHERE b.band=?1 AND b.bucket=?2 AND {guard} LIMIT ?3")) else {
            return Ok(Vec::new());
        };
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        'bands: for band in 0..4 {
            let key = bucket(&query, &medians, band);
            for bit in 0..9 {
                if Instant::now() >= deadline {
                    break 'bands;
                }
                let key = if bit == 8 { key } else { key ^ (1 << bit) };
                let wanted = if bit == 8 { 96 } else { 24 };
                let rows = st
                    .query_map(params![band as i64, key as i64, wanted], |r| {
                        Ok((
                            CodeHit {
                                id: r.get(0)?,
                                path: r.get(1)?,
                                rank: 0.0,
                                terms: code_terms::CodeTerms {
                                    head: r.get(2)?,
                                    symbols: r.get(3)?,
                                    ..Default::default()
                                },
                                row: r.get(4)?,
                            },
                            r.get::<_, Vec<u8>>(5)?,
                            r.get::<_, usize>(6)?,
                            r.get::<_, String>(7)?,
                        ))
                    })
                    .map_err(sql)?;
                for row in rows {
                    let (hit, data, dims, format) = row.map_err(sql)?;
                    if !seen.insert(hit.id.clone()) {
                        continue;
                    }
                    let v = decode_vector(&data, dims, &format)?;
                    if v.len() != query.len() {
                        continue;
                    }
                    let score = v.iter().zip(&query).map(|(a, b)| a * b).sum::<f32>();
                    if score > 0.0 {
                        out.push((hit, score));
                    }
                }
            }
        }
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.id.cmp(&b.0.id)));
        out.truncate(limit);
        Ok(out)
    }
    /// A found passage's comments and identifiers, read only for a passage about to be offered.
    pub fn code_terms_of(&self, hit: &CodeHit) -> Result<code_terms::CodeTerms> {
        let (prose, body) = self
            .connection
            .prepare_cached("SELECT prose,body FROM code_terms WHERE rowid=?1")
            .map_err(sql)?
            .query_row([hit.row], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(sql)?;
        Ok(code_terms::CodeTerms {
            head: hit.terms.head.clone(),
            symbols: hit.terms.symbols.clone(),
            prose,
            body,
        })
    }
    pub fn query_manifest(&self) -> Result<Option<crate::store::GenerationManifest>> {
        let available = self
            .connection
            .prepare("SELECT manifest FROM query_info WHERE singleton=1");
        if available.is_err() {
            return self.manifest();
        }
        let row:Option<String>=self.connection.query_row("SELECT q.manifest FROM query_info q JOIN query_revision r ON r.singleton=q.singleton AND r.generation=json_extract(q.manifest,'$.generation_id') WHERE q.singleton=1",[],|r|r.get(0)).optional().map_err(sql)?;
        row.map(|j| serde_json::from_str(&j).map_err(Error::from))
            .transpose()?
            .map(Some)
            .ok_or(Error::NotQueryable)
    }
    pub fn search_prompt(&self, prompt: &str, limit: usize) -> Result<Vec<String>> {
        let query = crate::instant_hooks::lexical_query(prompt);
        let Ok(mut st) = self
            .connection
            .prepare("SELECT doc FROM query_terms WHERE term=?1")
        else {
            return self.search(&query, limit);
        };
        let mut terms = Vec::new();
        for term in query.split(" OR ") {
            let token = term.trim_matches('"');
            let count: Option<u64> = st
                .query_row([token], |r| r.get(0))
                .optional()
                .map_err(sql)?;
            if let Some(n) = count.filter(|n| *n > 0) {
                terms.push((n, term));
            }
        }
        terms.sort();
        let selected = terms
            .into_iter()
            .take(crate::instant_hooks::lexical_rarest())
            .map(|(_, s)| s)
            .collect::<Vec<_>>()
            .join(" OR ");
        if selected.is_empty() {
            return Ok(Vec::new());
        }
        self.search(&selected, limit)
    }
    /// Chunks about a subject: those holding its most specific concepts together first, then any
    /// of its concepts, in full-text rank order; each id once.
    pub fn search_subject(
        &self,
        subject: &crate::subject::Subject,
        limit: usize,
    ) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for query in [subject.all_of(3), subject.all_of(2), subject.any_of()]
            .into_iter()
            .flatten()
        {
            for id in self.search(&query, limit)? {
                if seen.insert(id.clone()) {
                    out.push(id);
                }
            }
            if out.len() >= limit * 2 {
                break;
            }
        }
        Ok(out)
    }
    /// Chunks only a variant spelling of the subject finds, in full-text rank order.
    pub fn search_variants(
        &self,
        subject: &crate::subject::Subject,
        typed: &str,
        limit: usize,
    ) -> Result<Vec<String>> {
        match subject.variants_of(typed) {
            Some(query) => self.search(&query, limit),
            None => Ok(Vec::new()),
        }
    }
    pub fn dense_query(
        &self,
        prompt: &str,
        deadline: Instant,
        generation: &str,
    ) -> Result<Vec<PlaneHit>> {
        let Some(m) = self.query_manifest()? else {
            return Err(Error::NotQueryable);
        };
        if m.generation_id != generation
            || m.embedding_dimensions == 0
            || m.embedding_dimensions > 4096
        {
            return Err(Error::NotQueryable);
        }
        let query = query_vector(&self.connection, &m, prompt)?;
        let medians: Option<String> = self
            .connection
            .query_row(
                "SELECT medians FROM query_info WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None);
        let mut ids = BTreeSet::new();
        if let Some(medians) = medians {
            let medians: Vec<f32> = serde_json::from_str(&medians)?;
            if medians.len() != 32 || medians.iter().any(|v| !v.is_finite()) {
                return Err(Error::NotQueryable);
            }
            let mut st = self
                .connection
                .prepare(&format!("SELECT b.chunk_id FROM query_buckets b JOIN chunks c ON c.id=b.chunk_id WHERE b.band=?1 AND b.bucket=?2 AND {} LIMIT ?3",crate::source_readers::chunk_sql(self.caller_identity,"c")))
                .map_err(sql)?;
            for band in 0..4 {
                let key = bucket(&query, &medians, band);
                for bit in 0..9 {
                    let key = if bit == 8 { key } else { key ^ (1 << bit) };
                    let limit = if bit == 8 { 96 } else { 24 };
                    for id in st
                        .query_map(params![band as i64, key as i64, limit], |r| {
                            r.get::<_, String>(0)
                        })
                        .map_err(sql)?
                    {
                        ids.insert(id.map_err(sql)?);
                    }
                }
            }
        } else {
            // Small legacy stores have a fixed upper bound and preserve exact dense recall.
            if m.chunk_count <= 512 {
                let mut st = self
                    .connection
                    .prepare(&format!("SELECT v.chunk_id FROM vectors v JOIN chunks c ON c.id=v.chunk_id WHERE {} LIMIT 512",crate::source_readers::chunk_sql(self.caller_identity,"c")))
                    .map_err(sql)?;
                for id in st.query_map([], |r| r.get::<_, String>(0)).map_err(sql)? {
                    ids.insert(id.map_err(sql)?);
                }
            }
            for hit in self.search(&lexical_query(prompt), 128)? {
                ids.insert(hit);
            }
        }
        let mut hits = Vec::new();
        for id in ids {
            if Instant::now() >= deadline {
                return Err(Error::NotQueryable);
            }
            if let Some(v) = self.vector(&id)? {
                if v.len() != query.len() {
                    return Err(Error::NotQueryable);
                }
                let score = v.iter().zip(&query).map(|(a, b)| a * b).sum::<f32>();
                if score > 0.0 {
                    hits.push(PlaneHit {
                        chunk_id: id,
                        score,
                        reason: Some("checkpoint bucket cosine similarity".into()),
                    });
                }
            }
        }
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(a.chunk_id.cmp(&b.chunk_id))
        });
        hits.truncate(32);
        Ok(hits)
    }
}
fn query_vector(
    c: &rusqlite::Connection,
    m: &crate::store::GenerationManifest,
    prompt: &str,
) -> Result<Vec<f32>> {
    let embedder: Box<dyn Embedder> = if m.model_identity == "lorengine-hashing-v1" {
        Box::new(HashingEmbedder::new(
            m.embedding_dimensions,
            m.model_identity.clone(),
        ))
    } else {
        Box::new(StaticEmbedder::open_prepared(c, prompt)?)
    };
    if embedder.identity() != m.model_identity || embedder.dimensions() != m.embedding_dimensions {
        return Err(Error::NotQueryable);
    }
    embedder
        .embed_batch_role(&[prompt.into()], EmbedRole::Query)?
        .pop()
        .ok_or(Error::NotQueryable)
}
pub(crate) fn lexical_query(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| s.len() > 1)
        .take(24)
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(" OR ")
}
/// A finite query backend reads selected token rows, never the complete model.
pub struct PreparedEmbedder {
    path: PathBuf,
    identity: String,
    dimensions: usize,
    status: crate::types::ModelStatus,
}
impl PreparedEmbedder {
    pub fn open(path: &Path) -> Result<Self> {
        let store = LightStore::open_read_only(path, Instant::now() + Duration::from_secs(1))?;
        let m = store.query_manifest()?.ok_or(Error::NotQueryable)?;
        let sample = StaticEmbedder::open_prepared(&store.connection, "")?;
        if sample.identity() != m.model_identity {
            return Err(Error::NotQueryable);
        }
        Ok(Self {
            path: path.into(),
            identity: m.model_identity,
            dimensions: m.embedding_dimensions,
            status: sample.status(),
        })
    }
}
impl Embedder for PreparedEmbedder {
    fn identity(&self) -> String {
        self.identity.clone()
    }
    fn dimensions(&self) -> usize {
        self.dimensions
    }
    fn status(&self) -> crate::types::ModelStatus {
        self.status.clone()
    }
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let store =
            LightStore::open_read_only(&self.path, Instant::now() + Duration::from_secs(1))?;
        let m = store.query_manifest()?.ok_or(Error::NotQueryable)?;
        texts
            .iter()
            .map(|text| query_vector(&store.connection, &m, text))
            .collect()
    }
}
impl Store {
    pub(crate) fn query_generation(
        &self,
        query: &str,
        identity: crate::source_readers::CallerIdentity,
    ) -> Result<Option<Generation>> {
        if !self.is_light() {
            return self.load_current();
        }
        let path = self.light_path();
        if !path.exists() {
            return Ok(None);
        }
        let light = LightStore::open_read_only(&path, Instant::now() + Duration::from_secs(1))?
            .for_caller(identity);
        let Some(manifest) = light.query_manifest()? else {
            return Ok(None);
        };
        // Small stores retain exact retrieval, including all explicit authority contracts.
        if manifest.chunk_count <= 512 {
            let (manifest, files, chunks, embeddings) = light.load_all()?;
            crate::store::validate_generation(&manifest, &files, &chunks, &embeddings)?;
            return Ok(Some(Generation {
                manifest,
                files,
                chunks,
                embeddings,
                _reader: std::sync::Arc::new(
                    std::fs::File::open(&path).map_err(|source| Error::Io { path, source })?,
                ),
            }));
        }
        let mut ids = BTreeSet::new();
        for h in light.search(&lexical_query(query), 128)? {
            ids.insert(h);
        }
        // Spacing, joining and spelling variants of the question's subject ("sim linking" ~ "symlink").
        let vocabulary = StoreVocabulary {
            store: &light,
            documents: manifest.chunk_count,
        };
        let subject = crate::subject::Subject::of(query, Some(&vocabulary));
        for h in light.search_subject(&subject, 32)? {
            ids.insert(h);
        }
        for h in light.dense_query(
            query,
            Instant::now() + Duration::from_millis(500),
            &manifest.generation_id,
        )? {
            ids.insert(h.chunk_id);
        }
        let mut chunks = Vec::new();
        let mut embeddings = BTreeMap::new();
        for id in ids {
            if let Some(chunk) = light.chunk(&id)? {
                if let Some(v) = light.vector(&id)? {
                    embeddings.insert(id, v);
                }
                chunks.push(chunk);
            }
        }
        Ok(Some(Generation {
            manifest,
            files: vec![],
            chunks,
            embeddings,
            _reader: std::sync::Arc::new(
                std::fs::File::open(&path).map_err(|source| Error::Io { path, source })?,
            ),
        }))
    }
}

/// A store's word list (the checkpoint's vocabulary table) for weighing a prompt's subject.
pub struct StoreVocabulary<'a> {
    pub store: &'a LightStore,
    pub documents: u64,
}
impl crate::subject::Vocabulary for StoreVocabulary<'_> {
    fn documents(&self) -> Option<u64> {
        (self.documents > 0).then_some(self.documents)
    }
    fn starting_with(&self, prefix: &str, limit: usize) -> Option<Vec<(String, u64)>> {
        let mut st = self
            .store
            .connection
            .prepare_cached(
                "SELECT term,doc FROM query_terms WHERE term>=?1 AND term<?2 ORDER BY term LIMIT ?3",
            )
            .ok()?;
        let upper = format!("{prefix}\u{10ffff}");
        let rows = st
            .query_map(params![prefix, upper, limit as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
            })
            .ok()?;
        Some(rows.filter_map(std::result::Result::ok).collect())
    }
}
