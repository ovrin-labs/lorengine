//! T137: light store as the generation store (`indexing.store = "light"`), one-path incremental update.
use lorengine::{
    config::{Config, EmbeddingBackendKind},
    engine::Engine,
    store::Store,
    types::QueryOptions,
};
use std::{collections::BTreeMap, fs, path::Path};

fn config(store: &str) -> Config {
    let mut config = Config::default();
    config.embedding.backend = EmbeddingBackendKind::Hashing;
    config.corpus.roots = vec!["docs".into()];
    config.indexing.store = store.into();
    config
}
fn corpus(root: &Path) {
    fs::create_dir_all(root.join("docs/sub")).unwrap();
    for (name, body) in [
        ("a.md", "# Alpha\nNebula orchard copper lanterns.\n\n## Detail\nThe orchard keeps copper bells.\n"),
        ("b.md", "# Beta\nRiver delta silt and reed beds.\n"),
        ("c.rs", "fn orchard() -> u32 {\n    // copper counting\n    42\n}\n"),
        ("sub/d.md", "# Delta\nSilt, copper and a nebula of reeds.\n"),
    ] {
        fs::write(root.join("docs").join(name), body).unwrap();
    }
}
/// Every stored row of every file except `skip`: chunk metadata, content and vector bytes.
fn rows_except(store: &Store, skip: &str) -> BTreeMap<String, String> {
    let generation = store.load_current().unwrap().unwrap();
    generation
        .chunks
        .iter()
        .filter(|c| c.file_path != skip)
        .map(|c| {
            (
                c.id.clone(),
                format!(
                    "{}|{:?}",
                    serde_json::to_string(c).unwrap(),
                    generation.embeddings[&c.id]
                ),
            )
        })
        .collect()
}
fn ids_of(store: &Store, path: &str) -> Vec<String> {
    let generation = store.load_current().unwrap().unwrap();
    generation
        .chunks
        .iter()
        .filter(|c| c.file_path == path)
        .map(|c| c.id.clone())
        .collect()
}
fn sqlite_count(root: &Path, sql: &str) -> i64 {
    rusqlite::Connection::open(root.join(".lorengine/index/light.sqlite"))
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}
fn assert_status_matches(engine: &Engine, root: &Path) {
    let status = engine.status().unwrap();
    assert_eq!(
        status.chunk_count as i64,
        sqlite_count(root, "SELECT count(*) FROM chunks")
    );
    assert_eq!(
        status.embedding_count as i64,
        sqlite_count(root, "SELECT count(*) FROM vectors")
    );
    assert_eq!(
        status.file_count as i64,
        sqlite_count(root, "SELECT count(*) FROM files")
    );
    // The configless reader (client observation) follows the backend marker to the same numbers.
    let offline = Store::new(&std::fs::canonicalize(root).unwrap())
        .status()
        .unwrap();
    assert_eq!(
        (
            offline.file_count,
            offline.chunk_count,
            offline.generation_id
        ),
        (status.file_count, status.chunk_count, status.generation_id)
    );
}

#[test]
fn t137_one_file_add_change_delete_touch_only_that_file() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    corpus(root);
    let engine = Engine::open(root, config("light")).unwrap();
    let store = Store::with_backend(&fs::canonicalize(root).unwrap(), true);
    let full = engine.sync().unwrap();
    assert!(
        !root.join(".lorengine/index/generations").exists(),
        "light store writes no JSON generation"
    );
    assert_status_matches(&engine, root);

    // add
    fs::write(root.join("docs/e.md"), "# Echo\nA new copper page.\n").unwrap();
    let before = rows_except(&store, "docs/e.md");
    let added = engine.index_path(&root.join("docs/e.md")).unwrap();
    assert_ne!(added.generation_id, full.generation_id);
    assert_eq!(added.file_count, full.file_count + 1);
    assert!(!ids_of(&store, "docs/e.md").is_empty());
    assert_eq!(
        rows_except(&store, "docs/e.md"),
        before,
        "add left other rows untouched"
    );
    assert_status_matches(&engine, root);
    println!(
        "add: files {} -> {}, chunks {} -> {}",
        full.file_count, added.file_count, full.chunk_count, added.chunk_count
    );

    // change
    let stale = ids_of(&store, "docs/a.md");
    fs::write(
        root.join("docs/a.md"),
        "# Alpha revised\nOnly zephyr marble remains.\n",
    )
    .unwrap();
    let before = rows_except(&store, "docs/a.md");
    let changed = engine.index_path(&root.join("docs/a.md")).unwrap();
    let fresh = ids_of(&store, "docs/a.md");
    assert!(!fresh.is_empty());
    assert!(
        stale.iter().all(|id| !fresh.contains(id)),
        "stale chunks of the edited file are gone"
    );
    for id in &stale {
        assert_eq!(
            sqlite_count(
                root,
                &format!("SELECT count(*) FROM chunks WHERE id='{id}'")
            ),
            0
        );
        assert_eq!(
            sqlite_count(
                root,
                &format!("SELECT count(*) FROM vectors WHERE chunk_id='{id}'")
            ),
            0
        );
    }
    assert_eq!(
        rows_except(&store, "docs/a.md"),
        before,
        "change left other rows untouched"
    );
    let pack = engine
        .query("zephyr marble", QueryOptions::default())
        .unwrap();
    assert!(
        serde_json::to_string(&pack).unwrap().contains("docs/a.md"),
        "new content is queryable"
    );
    assert_eq!(
        sqlite_count(
            root,
            "SELECT count(*) FROM chunks_fts WHERE chunks_fts MATCH 'lanterns'"
        ),
        0,
        "FTS has no stale text"
    );
    assert_status_matches(&engine, root);
    println!(
        "change: stale {} removed, fresh {}, chunks {}",
        stale.len(),
        fresh.len(),
        changed.chunk_count
    );

    // delete
    let gone = ids_of(&store, "docs/b.md");
    fs::remove_file(root.join("docs/b.md")).unwrap();
    let before = rows_except(&store, "docs/b.md");
    let deleted = engine.index_path(&root.join("docs/b.md")).unwrap();
    assert!(ids_of(&store, "docs/b.md").is_empty());
    assert_eq!(deleted.file_count, changed.file_count - 1);
    assert_eq!(deleted.chunk_count, changed.chunk_count - gone.len() as u64);
    assert_eq!(
        rows_except(&store, "docs/b.md"),
        before,
        "delete left other rows untouched"
    );
    assert_status_matches(&engine, root);
    println!(
        "delete: files {} chunks {}",
        deleted.file_count, deleted.chunk_count
    );

    // The incremental result equals a full rebuild of the same tree.
    let incremental = store.load_current().unwrap().unwrap();
    let rebuilt = engine.sync().unwrap();
    let after = store.load_current().unwrap().unwrap();
    assert_eq!(rebuilt.source_digest, incremental.manifest.source_digest);
    let unstamped = |cs: &[lorengine::types::Chunk]| {
        cs.iter()
            .cloned()
            .map(|mut c| {
                c.indexed_at_unix_ms = 0;
                c
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        unstamped(&after.chunks),
        unstamped(&incremental.chunks),
        "same rows apart from the index timestamp"
    );
    assert_eq!(after.embeddings, incremental.embeddings);
    println!(
        "incremental == full rebuild: digest {}",
        rebuilt.source_digest
    );
}

#[test]
fn t137_failed_update_is_atomic() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    corpus(root);
    let engine = Engine::open(root, config("light")).unwrap();
    let store = Store::with_backend(&fs::canonicalize(root).unwrap(), true);
    engine.sync().unwrap();
    let before = store.load_current().unwrap().unwrap();
    // Inject a failure inside the transaction, after the scope's rows were deleted.
    rusqlite::Connection::open(root.join(".lorengine/index/light.sqlite")).unwrap().execute_batch(
        "CREATE TRIGGER t137_fail BEFORE INSERT ON chunks WHEN new.content LIKE '%FAILME%' BEGIN SELECT RAISE(ABORT,'t137 injected'); END;").unwrap();
    fs::write(
        root.join("docs/a.md"),
        "# Alpha\nFAILME replacement text.\n",
    )
    .unwrap();
    let error = engine.index_path(&root.join("docs/a.md")).unwrap_err();
    println!("injected failure: {error}");
    let after = store.load_current().unwrap().unwrap();
    assert_eq!(after.manifest.generation_id, before.manifest.generation_id);
    assert_eq!(after.chunks, before.chunks);
    assert_eq!(after.files, before.files);
    assert_eq!(after.embeddings, before.embeddings);
    assert!(
        engine.query("lanterns", QueryOptions::default()).is_ok(),
        "old content still served"
    );
}

#[test]
fn t137_query_parity_json_and_light() {
    let json_dir = tempfile::tempdir().unwrap();
    let light_dir = tempfile::tempdir().unwrap();
    corpus(json_dir.path());
    corpus(light_dir.path());
    let json = Engine::open(json_dir.path(), config("json")).unwrap();
    let light = Engine::open(light_dir.path(), config("light")).unwrap();
    json.sync().unwrap();
    light.sync().unwrap();
    // Ranked top results (ids, order, planes) must match; recency floats drift with the clock.
    // Exercise the incremental path on both, same edit.
    for dir in [json_dir.path(), light_dir.path()] {
        fs::write(
            dir.join("docs/b.md"),
            "# Beta\nRiver delta silt, copper reeds and nebula mud.\n",
        )
        .unwrap();
    }
    json.index_path(&json_dir.path().join("docs/b.md")).unwrap();
    light
        .index_path(&light_dir.path().join("docs/b.md"))
        .unwrap();
    let (js, ls) = (json.status().unwrap(), light.status().unwrap());
    assert_eq!(
        (js.file_count, js.chunk_count, js.embedding_count),
        (ls.file_count, ls.chunk_count, ls.embedding_count)
    );
    for query in [
        "copper orchard",
        "nebula",
        "silt reeds",
        "fn orchard",
        "delta",
    ] {
        let a = json.query(query, QueryOptions::default()).unwrap();
        let b = light.query(query, QueryOptions::default()).unwrap();
        let ids = |p: &lorengine::types::ContextPack| {
            let v = serde_json::to_value(p).unwrap();
            [
                "primary_anchors",
                "authority_anchors",
                "supporting_evidence",
                "structural_neighbors",
            ]
            .map(|k| {
                v[k].as_array()
                    .unwrap()
                    .iter()
                    .map(|e| {
                        format!(
                            "{} {} {}",
                            e["chunk_id"], e["file_path"], e["provenance"]["planes"]
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .join("\n")
        };
        assert_eq!(ids(&a), ids(&b), "query `{query}` differs between stores");
        println!(
            "parity `{query}`: {} anchors, {} evidence",
            a.primary_anchors.len(),
            a.supporting_evidence.len()
        );
    }
}

#[test]
fn t137_default_store_is_light_and_key_is_checked() {
    assert_eq!(Config::default().indexing.store, "light");
    let mut bad = config("json");
    bad.indexing.store = "sqlite".into();
    assert!(bad.validate().is_err());
}

mod resume {
    use super::*;
    use lorengine::{
        embedder::{Embedder, HashingEmbedder},
        types::ModelStatus,
        Error, Result,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    /// Hashing embedder that counts texts and stops the job (error) after `fail_after` batches.
    struct Stopping {
        inner: HashingEmbedder,
        texts: Arc<AtomicUsize>,
        batches: AtomicUsize,
        fail_after: usize,
    }
    impl Embedder for Stopping {
        fn identity(&self) -> String {
            self.inner.identity()
        }
        fn dimensions(&self) -> usize {
            self.inner.dimensions()
        }
        fn status(&self) -> ModelStatus {
            self.inner.status()
        }
        fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
            if self.batches.fetch_add(1, Ordering::SeqCst) >= self.fail_after {
                return Err(Error::Embedding("t137 stop mid-build".into()));
            }
            self.texts.fetch_add(texts.len(), Ordering::SeqCst);
            self.inner.embed_batch(texts)
        }
    }
    fn engine(root: &Path, texts: Arc<AtomicUsize>, fail_after: usize) -> Engine {
        let mut c = config("light");
        c.indexing.checkpoint_files = 5;
        c.embedding.batch_size = 4;
        let inner = HashingEmbedder::new(c.embedding.dimensions, c.embedding.model_id.clone());
        Engine::open_with_embedder(
            root,
            c,
            Box::new(Stopping {
                inner,
                texts,
                batches: AtomicUsize::new(0),
                fail_after,
            }),
        )
        .unwrap()
    }
    fn fixture(root: &Path) {
        for i in 0..40 {
            let dir = root.join(format!("docs/g{}", i % 4));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(format!("f{i:02}.md")), format!("# File {i}\nresume token{i} copper {}.\n\n## More\nsecond section {i} nebula.\n", i * 7)).unwrap();
        }
    }
    /// Everything a query can read: chunk rows, vector bytes, FTS rows, files and manifest counts.
    type Snapshot = (
        Vec<(String, String, Vec<u8>)>,
        Vec<(i64, String)>,
        Vec<String>,
        (u64, u64, u64),
    );
    fn snapshot(root: &Path) -> Snapshot {
        let db = rusqlite::Connection::open(root.join(".lorengine/index/light.sqlite")).unwrap();
        let mut s = db.prepare("SELECT c.id,c.metadata,v.data FROM chunks c JOIN vectors v ON v.chunk_id=c.id ORDER BY c.id").unwrap();
        let mut chunks = s
            .query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get(2)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect::<Vec<(String, String, Vec<u8>)>>();
        // Index time and fixture mtimes differ between the two trees by construction; nothing else may.
        for c in &mut chunks {
            let mut v: serde_json::Value = serde_json::from_str(&c.1).unwrap();
            v["indexed_at_unix_ms"] = 0.into();
            v["modified_at_unix_ms"] = 0.into();
            c.1 = v.to_string();
        }
        let mut s = db.prepare("SELECT count(*), group_concat(content, '|') FROM (SELECT f.content FROM chunks_fts f ORDER BY f.content)").unwrap();
        let fts = s
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let mut s = db.prepare("SELECT path FROM files ORDER BY path").unwrap();
        let files = s
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let m = Store::with_backend(&fs::canonicalize(root).unwrap(), true)
            .light_manifest()
            .unwrap()
            .unwrap();
        (
            chunks,
            fts,
            files,
            (m.file_count, m.chunk_count, m.embedding_count),
        )
    }
    #[test]
    fn t137_stopped_build_resumes_from_checkpoint_and_equals_uninterrupted() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fixture(a.path());
        fixture(b.path());
        let whole = Arc::new(AtomicUsize::new(0));
        let reference = engine(a.path(), whole.clone(), usize::MAX).sync().unwrap();
        let total = whole.load(Ordering::SeqCst);

        let first = Arc::new(AtomicUsize::new(0));
        let error = engine(b.path(), first.clone(), 7).sync().unwrap_err();
        let kept = Store::with_backend(&fs::canonicalize(b.path()).unwrap(), true)
            .light_manifest()
            .unwrap()
            .expect("a checkpoint was committed");
        assert!(
            kept.file_count > 0 && kept.file_count < reference.file_count,
            "stopped mid-build after >= 1 checkpoint"
        );
        let embedded_before_stop = first.load(Ordering::SeqCst);
        let second = Arc::new(AtomicUsize::new(0));
        let resumed_engine = engine(b.path(), second.clone(), usize::MAX);
        let resumed = resumed_engine.sync().unwrap();
        let receipt = resumed_engine.recent_job_receipt().unwrap().unwrap();
        let re_embedded = second.load(Ordering::SeqCst);
        assert_eq!(
            re_embedded as u64,
            reference.chunk_count - kept.chunk_count,
            "committed chunks were not re-embedded"
        );
        assert_eq!(receipt.reused, kept.chunk_count);
        assert_eq!(
            snapshot(a.path()),
            snapshot(b.path()),
            "resumed index identical to uninterrupted build"
        );
        assert_eq!(resumed.source_digest, reference.source_digest);
        let out = serde_json::json!({
            "fixture": {"files": reference.file_count, "chunks": reference.chunk_count, "checkpoint_files": 5, "batch_size": 4},
            "uninterrupted": {"embedded": total},
            "stopped": {"error": error.to_string(), "committed_files": kept.file_count, "committed_chunks": kept.chunk_count, "embedded_before_stop": embedded_before_stop},
            "resumed": {"embedded": re_embedded, "reused": receipt.reused, "files": resumed.file_count, "chunks": resumed.chunk_count},
            "identical_to_uninterrupted": {"chunk_ids_metadata_vectors": true, "fts_rows": true, "files": true, "manifest_counts": true, "source_digest": true}
        });
        println!("T137_RESUME {out}");
        if let Some(path) = std::env::var_os("T137_RESUME_OUT") {
            fs::write(path, serde_json::to_string_pretty(&out).unwrap()).unwrap();
        }
    }
}
