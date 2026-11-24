use lorengine::{
    light_store::{decode_vector, encode_vector, LightStore},
    store::{Generation, Store},
    types::*,
};
use std::{collections::BTreeMap, fs, path::Path, process::Command};
fn fixture(root: &Path, text: &str) -> Generation {
    let content_hash = blake3::hash(text.as_bytes()).to_hex().to_string();
    let path = "synthetic.md";
    let id = blake3::hash(format!("{path}\0{}\0{}\0{content_hash}", 1, 1).as_bytes())
        .to_hex()
        .to_string();
    let chunk = Chunk {
        id: id.clone(),
        content_hash: content_hash.clone(),
        file_path: path.into(),
        corpus: CorpusKind::Project,
        chunk_type: ChunkType::Document,
        language: Some(Language::Markdown),
        symbol: None,
        section_headers: vec!["Synthetic".into()],
        content: text.into(),
        line_start: 1,
        line_end: 1,
        modified_at_unix_ms: 123,
        indexed_at_unix_ms: 456,
        session_id: Some("synthetic-session".into()),
        turn_start: Some(7),
        turn_end: Some(8),
        metadata: BTreeMap::from([
            ("author".into(), "operator".into()),
            ("layer".into(), "source".into()),
        ]),
        source_reference: Some(SourceReference {
            schema_version: 1,
            source_id: "synthetic-source-id".into(),
            source_kind: SourceKind::Document,
            admitted_path: path.into(),
            admitted_blake3: content_hash.clone(),
            original_path: Some("original.md".into()),
            original_blake3: Some(content_hash.clone()),
            locator: SourceLocator {
                line_start: Some(1),
                line_end: Some(1),
                ..Default::default()
            },
            standing: SourceStanding::Original,
            authority: AuthorityStanding::Governance,
            supersedes: vec!["synthetic-old".into()],
            annotations: BTreeMap::from([("scope".into(), "working".into())]),
        }),
    };
    let file = FileRecord {
        path: path.into(),
        size_bytes: text.len() as u64,
        modified_at_unix_ms: 123,
        content_hash,
        chunk_ids: vec![id.clone()],
        corpus: CorpusKind::Project,
    };
    let store = Store::new(root);
    let manifest = store
        .commit_with_metadata(
            vec![file],
            vec![chunk],
            BTreeMap::from([(id, vec![0.25, -1.5, 0.0])]),
            "synthetic-model".into(),
            3,
            vec![SourceOmission {
                path: "synthetic-empty".into(),
                code: OmissionCode::Empty,
                detail: "synthetic".into(),
            }],
            Some(EmbeddingReuseIdentity {
                model_id: "synthetic-model".into(),
                command_blake3: Some("a".repeat(64)),
                model_blake3: Some("b".repeat(64)),
                preprocessing_identity: Some("synthetic-v1".into()),
                configured_preprocessing_identity: None,
            }),
        )
        .unwrap();
    store.load(&manifest.generation_id).unwrap()
}
#[test]
fn compact_vector_format_and_rejections() {
    let values = [0.25, -1.5, -0.0];
    let bytes = encode_vector(&values, 3).unwrap();
    assert_eq!(bytes.len(), 12);
    assert_eq!(&bytes[0..4], &0.25f32.to_le_bytes());
    let restored = decode_vector(&bytes, 3, "f32-le-v1").unwrap();
    assert_eq!(
        restored.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        values.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
    );
    assert!(encode_vector(&values, 2).is_err());
    assert!(encode_vector(&[], 0).is_err());
    assert!(encode_vector(&[f32::NAN], 1).is_err());
    assert!(decode_vector(&bytes, 2, "f32-le-v1").is_err());
    assert!(decode_vector(&bytes, 3, "unknown").is_err());
    assert!(decode_vector(&[0; 11], 3, "f32-le-v1").is_err());
    assert!(decode_vector(&f32::INFINITY.to_le_bytes(), 1, "f32-le-v1").is_err());
}
#[test]
fn fts_roundtrip_upsert_reopen_and_atomic_failure() {
    let temporary = tempfile::tempdir().unwrap();
    let root = std::env::var_os("T113_EVIDENCE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| temporary.path().to_owned());
    fs::create_dir_all(&root).unwrap();
    let generation = fixture(&root.join("synthetic-project"), "nebula orchard copper");
    let path = root.join("store.sqlite");
    let mut store = LightStore::open(&path).unwrap();
    store.migrate(&generation).unwrap();
    let id = &generation.chunks[0].id;
    assert_eq!(store.search("nebula", 10).unwrap(), vec![id.clone()]);
    assert_eq!(
        store.search("\"nebula orchard\"", 10).unwrap(),
        vec![id.clone()]
    );
    assert!(store.search("absent", 10).unwrap().is_empty());
    assert_eq!(store.chunk(id).unwrap().unwrap(), generation.chunks[0]);
    assert_eq!(store.files().unwrap(), generation.files);
    assert_eq!(
        store.vector(id).unwrap().unwrap(),
        generation.embeddings[id]
    );
    let db = rusqlite::Connection::open(&path).unwrap();
    let before: i64 = db
        .query_row("SELECT rowid FROM chunks", [], |r| r.get(0))
        .unwrap();
    let mut changed = generation.chunks.clone();
    changed[0].metadata.insert("updated".into(), "yes".into());
    store
        .replace(
            &generation.manifest,
            &generation.files,
            &changed,
            &generation.embeddings,
        )
        .unwrap();
    let after: i64 = db
        .query_row("SELECT rowid FROM chunks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(before, after);
    store.migrate(&generation).unwrap();
    // Force a SQL failure at activation, after all row writes and deletions.
    db.execute_batch("CREATE TRIGGER reject_activation BEFORE UPDATE ON store_info BEGIN SELECT RAISE(ABORT,'synthetic activation failure'); END;").unwrap();
    let other = fixture(&root.join("other-project"), "comet cedar silver");
    let failure = store.migrate(&other).unwrap_err();
    assert_eq!(store.search("nebula", 10).unwrap(), vec![id.clone()]);
    assert!(store.search("comet", 10).unwrap().is_empty());
    assert_eq!(
        store.manifest().unwrap().unwrap().generation_id,
        generation.manifest.generation_id
    );
    db.execute_batch("DROP TRIGGER reject_activation;").unwrap();
    let mut wrong = generation.embeddings.clone();
    wrong.insert(id.clone(), vec![1.0]);
    assert!(store
        .replace(
            &generation.manifest,
            &generation.files,
            &generation.chunks,
            &wrong
        )
        .is_err());
    let mut orphan = generation.embeddings.clone();
    orphan.insert("orphan".into(), vec![1.0; 3]);
    assert!(store
        .replace(
            &generation.manifest,
            &generation.files,
            &generation.chunks,
            &orphan
        )
        .is_err());
    let mut broken = generation.chunks.clone();
    broken[0].id = "invalid".into();
    assert!(store
        .replace(
            &generation.manifest,
            &generation.files,
            &broken,
            &generation.embeddings
        )
        .is_err());
    drop(store);
    let store = LightStore::open(&path).unwrap();
    assert_eq!(store.chunk(id).unwrap().unwrap(), generation.chunks[0]);
    assert_eq!(
        store.vector(id).unwrap().unwrap(),
        generation.embeddings[id]
    );
    fs::write(root.join("expected.json"),serde_json::to_vec_pretty(&serde_json::json!({"manifest":generation.manifest,"files":generation.files,"chunks":generation.chunks,"embeddings":generation.embeddings})).unwrap()).unwrap();
    fs::write(root.join("atomicity.json"),serde_json::to_vec(&serde_json::json!({"activation_error_class":failure.public_class(),"rowid_before":before,"rowid_after_upsert":after,"old_generation":generation.manifest.generation_id,"rejected_generation":other.manifest.generation_id})).unwrap()).unwrap();
    // Execute actual commands against the tiny native JSON-format fixture only.
    let bin = env!("CARGO_BIN_EXE_lorengine-light-store");
    let output = Command::new(bin)
        .args(["migrate", "--project"])
        .arg(root.join("synthetic-project"))
        .args([
            "--generation",
            &generation.manifest.generation_id,
            "--database",
        ])
        .arg(root.join("migrated.sqlite"))
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::write(root.join("migration.stdout.json"), &output.stdout).unwrap();
    let output = Command::new(bin)
        .args(["measure", "--project"])
        .arg(root.join("synthetic-project"))
        .args([
            "--generation",
            &generation.manifest.generation_id,
            "--database",
        ])
        .arg(root.join("measured.sqlite"))
        .args(["--query", "nebula", "--repeats", "5"])
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::write(root.join("measurements.json"), &output.stdout).unwrap();
    // Actual migration entry point failure cannot disturb a previous destination.
    let malformed = root
        .join("synthetic-project/.lorengine/index/generations")
        .join(&generation.manifest.generation_id)
        .join("embeddings.json");
    fs::write(&malformed, "{}").unwrap();
    let output = Command::new(bin)
        .args(["migrate", "--project"])
        .arg(root.join("synthetic-project"))
        .args([
            "--generation",
            &generation.manifest.generation_id,
            "--database",
        ])
        .arg(root.join("migrated.sqlite"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    fs::write(root.join("migration-failure.json"),serde_json::to_vec(&serde_json::json!({"exit_code":output.status.code(),"stderr_class":String::from_utf8_lossy(&output.stderr).trim()})).unwrap()).unwrap();
    let store = LightStore::open(&root.join("migrated.sqlite")).unwrap();
    assert_eq!(store.chunk(id).unwrap().unwrap(), generation.chunks[0]);
    // Repair the synthetic fixture for dispatcher reproducibility.
    fs::write(
        malformed,
        serde_json::to_vec(&generation.embeddings).unwrap(),
    )
    .unwrap();
}
#[test]
fn successful_replacement_removes_stale_fts_rows() {
    let root = tempfile::tempdir().unwrap();
    let one = fixture(&root.path().join("one"), "nebula orchard");
    let two = fixture(&root.path().join("two"), "comet cedar");
    let mut store = LightStore::open(&root.path().join("store.sqlite")).unwrap();
    store.migrate(&one).unwrap();
    store.migrate(&two).unwrap();
    assert!(store.search("nebula", 10).unwrap().is_empty());
    assert_eq!(
        store.search("comet", 10).unwrap(),
        vec![two.chunks[0].id.clone()]
    );
    assert!(store.vector(&one.chunks[0].id).unwrap().is_none());
}

#[test]
fn subtree_delta_preserves_prefix_neighbors_and_literal_wildcards() {
    let temp = tempfile::tempdir().unwrap();
    for name in [
        "a_%/one.md",
        "a_%/sub/two.md",
        "a_%/é.md",
        "a_%0.md",
        "aXX/three.md",
        "a_%é.md",
    ] {
        let path = temp.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("Scope boundary source {name}.\n")).unwrap();
    }
    let engine = lorengine::engine::Engine::open(temp.path(), Default::default()).unwrap();
    let manifest = engine.sync().unwrap();
    let mut store = LightStore::open(&temp.path().join(".lorengine/index/light.sqlite")).unwrap();
    let result = store
        .apply_delta_scopes(&["a_%"], &[], &[], &BTreeMap::new(), manifest)
        .unwrap();
    assert_eq!(
        store.file_paths().unwrap(),
        ["aXX/three.md", "a_%0.md", "a_%é.md"]
    );
    assert_eq!(
        (
            result.file_count,
            result.chunk_count,
            result.embedding_count
        ),
        (3, 3, 3)
    );
    let result = store
        .apply_delta_scopes(&["a_%0.md"], &[], &[], &BTreeMap::new(), result)
        .unwrap();
    assert_eq!(store.file_paths().unwrap(), ["aXX/three.md", "a_%é.md"]);
    assert_eq!(
        (
            result.file_count,
            result.chunk_count,
            result.embedding_count
        ),
        (2, 2, 2)
    );
}
