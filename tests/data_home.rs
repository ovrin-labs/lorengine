//! The his-words readers follow the configured data home and private side, end to end on planted
//! entries only: an update against a temporary data home reads its planted sessions and notes and
//! nothing else, and with no private side configured no private reader runs and nothing private
//! is written. The real home is never a fallback.
use lorengine::{config::Config, engine::Engine, light_store::LightStore};
use serde_json::json;
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

fn put(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A data home laid out as the embedded policy expects: sessions and notes where a home keeps
/// them, a manifest and one canon file of its own.
fn plant(home: &Path) {
    put(
        home,
        "ovrin.build.json",
        r#"{"schema":"ovrin.namespace_build/v3","roots":[{"role":"constitution","dir":"canon"},{"role":"memory","dir":"memory"}],"projects":{}}"#,
    );
    put(home, "canon/rule.md", "Preserve the original source.\n");
    let typed = json!({"type":"user","sessionId":"planted-own","cwd":home,"uuid":"u1",
        "timestamp":"2026-10-03T12:00:00Z","origin":{"kind":"human"},"promptSource":"typed",
        "turnOrigin":"human","message":{"role":"user","content":"planted quillharbor intent"}});
    put(
        home,
        ".claude/projects/-planted/own.jsonl",
        &format!("{typed}\n"),
    );
    let meeting = ".local/share/voxtype/meetings/2026-10-05-2026-10-05-09_00";
    put(home, &format!("{meeting}/transcript.json"), &json!({"segments":[
        {"source":"microphone","speaker_id":"You","chunk_id":0,"start_ms":0,"text":"planted quillvoice intent"}]}).to_string());
    put(
        home,
        &format!("{meeting}/metadata.json"),
        &json!({"started_at":"2026-10-05T13:00:00Z"}).to_string(),
    );
}

fn config(home: &Path) -> Config {
    let mut config = Config::default();
    config.embedding.backend = lorengine::config::EmbeddingBackendKind::Hashing;
    config.indexing.policy_v2 = true;
    config.indexing.state_root = Some(home.to_path_buf());
    config.indexing.namespace_manifest = Some(home.join("ovrin.build.json"));
    config.corpus.roots = vec!["canon".into()];
    config
}

/// Every source path a store recorded.
fn recorded(store: &Path) -> Vec<String> {
    let db = rusqlite::Connection::open(store).unwrap();
    let mut out = Vec::new();
    for sql in [
        "SELECT path FROM native_sources",
        "SELECT source FROM native_records",
        "SELECT file_path FROM chunks",
    ] {
        let mut st = db.prepare(sql).unwrap();
        out.extend(
            st.query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .flatten(),
        );
    }
    out
}

#[test]
fn an_update_reads_only_the_configured_data_home() {
    let t = tempfile::tempdir().unwrap();
    let home = t.path().join("home");
    let words = t.path().join("private");
    plant(&home);
    // The namespace lives elsewhere, as on a demo: its folder stands for the real home and holds
    // a session of its own that the update must never read.
    let namespace = t.path().join("real");
    plant(&namespace);
    let decoy = json!({"type":"user","sessionId":"real-own","cwd":namespace,"uuid":"r1",
        "timestamp":"2026-10-03T12:00:00Z","origin":{"kind":"human"},"promptSource":"typed",
        "turnOrigin":"human","message":{"role":"user","content":"real quillsecret intent"}});
    put(
        &namespace,
        ".claude/projects/-real/own.jsonl",
        &format!("{decoy}\n"),
    );
    let mut config = config(&home);
    config.indexing.namespace_manifest = Some(namespace.join("ovrin.build.json"));
    config.indexing.words_root = Some(words.clone());
    let engine = Engine::open(&namespace, config).unwrap();
    engine.update(&[]).unwrap();
    let (private, _) = engine.words_store_paths();
    assert!(
        private.starts_with(&words),
        "the private store is the configured one"
    );
    // (a) The planted session and note are read.
    let store = LightStore::open_read_only(&private, Instant::now() + Duration::from_secs(5))
        .unwrap()
        .for_caller(lorengine::source_readers::CallerIdentity::Own);
    assert_eq!(store.search("quillharbor", 4).unwrap().len(), 1);
    assert_eq!(store.search("quillvoice", 4).unwrap().len(), 1);
    assert!(store.search("quillsecret", 4).unwrap().is_empty());
    // (b) Every source it recorded lies in the data home: nothing under the real home was read.
    let paths = recorded(&private);
    assert!(!paths.is_empty());
    for path in &paths {
        let path = path.split(":line:").next().unwrap_or(path);
        assert!(
            Path::new(path).starts_with(&home) || !path.starts_with('/'),
            "read outside the data home: {path}"
        );
    }
    // Nothing private was written beside the working state.
    assert!(!home.join(".lorengine/index/private.sqlite").exists());
}

#[test]
fn with_no_private_side_no_private_reader_runs() {
    let t = tempfile::tempdir().unwrap();
    let home = t.path().join("home");
    plant(&home);
    let engine = Engine::open(&home, config(&home)).unwrap();
    assert!(engine.private_stores().is_none());
    engine.update(&[]).unwrap();
    let (private, agent) = engine.words_store_paths();
    assert!(
        !private.exists() && !agent.exists(),
        "no private store written"
    );
    // No private store anywhere in the data home or beside it.
    let mut stack = vec![t.path().to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                assert!(
                    !name.starts_with("private.sqlite") && !name.starts_with("agent.sqlite"),
                    "private store written: {}",
                    path.display()
                );
            }
        }
    }
}
