//! Checkpoint updates over private, synthetic trees. No models or network.
use lorengine::{
    config::{Config, EmbeddingBackendKind},
    embedder::{Embedder, HashingEmbedder},
    engine::Engine,
    store::Store,
    types::{ModelStatus, QueryOptions},
    Result,
};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

struct Counting {
    inner: HashingEmbedder,
    calls: Arc<AtomicUsize>,
    slow: bool,
    marker: Option<std::path::PathBuf>,
}
impl Embedder for Counting {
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
        self.calls.fetch_add(texts.len(), Ordering::SeqCst);
        if let Some(p) = &self.marker {
            fs::write(p, "embedding").unwrap();
        }
        if self.slow {
            std::thread::sleep(Duration::from_millis(600));
        }
        self.inner.embed_batch(texts)
    }
}
fn config() -> Config {
    let mut c = Config::default();
    c.embedding.backend = EmbeddingBackendKind::Hashing;
    c.corpus.roots = vec!["docs".into()];
    c.indexing.store = "light".into();
    c
}
fn engine(
    root: &Path,
    c: Config,
    calls: Arc<AtomicUsize>,
    slow: bool,
    marker: Option<std::path::PathBuf>,
) -> Engine {
    let inner = HashingEmbedder::new(c.embedding.dimensions, c.embedding.model_id.clone());
    Engine::open_with_embedder(
        root,
        c,
        Box::new(Counting {
            inner,
            calls,
            slow,
            marker,
        }),
    )
    .unwrap()
}
fn fixture(root: &Path) {
    fs::create_dir_all(root.join("docs")).unwrap();
    for i in 0..3 {
        fs::write(
            root.join(format!("docs/f{i}.md")),
            format!("# Fixture {i}\nnebula orchard token{i}\n"),
        )
        .unwrap();
    }
}
fn store(root: &Path) -> Store {
    Store::with_backend(&fs::canonicalize(root).unwrap(), true)
}
#[test]
fn edit_is_idle_until_checkpoint_then_current_and_measured() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let calls = Arc::new(AtomicUsize::new(0));
    let e = engine(t.path(), config(), calls.clone(), false, None);
    let initial = e.update(&[]).unwrap().unwrap();
    calls.store(0, Ordering::SeqCst);
    let unchanged = e.update(&[]).unwrap().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(unchanged.cost.chunks_embedded, 0);
    fs::write(
        t.path().join("docs/f0.md"),
        "# Changed\nzephyr marble new retrieval\n",
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(
        e.generation_info().unwrap().unwrap().generation_id,
        unchanged.generation_id
    );
    let start = Instant::now();
    let changed = e.update(&[]).unwrap().unwrap();
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(changed.cost.files_embedded, 1);
    assert!(changed.cost.chunks_embedded > 0);
    assert!(changed.cost.peak_resident_bytes > 0 && changed.cost.threads > 0);
    assert!(
        serde_json::to_string(&e.query("zephyr marble", QueryOptions::default()).unwrap())
            .unwrap()
            .contains("docs/f0.md")
    );
    println!(
        "initial cost={}\none-file cost={}\nidle edit unchanged; checkpoint elapsed={:?}",
        serde_json::to_string(&initial.cost).unwrap(),
        serde_json::to_string(&changed.cost).unwrap(),
        start.elapsed()
    );
}
#[test]
fn whole_fixture_root_moves_with_zero_embed_calls() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let calls = Arc::new(AtomicUsize::new(0));
    engine(t.path(), config(), calls.clone(), false, None)
        .update(&[])
        .unwrap();
    let before = store(t.path()).load_current().unwrap().unwrap();
    fs::rename(t.path().join("docs"), t.path().join("renamed-root")).unwrap();
    calls.store(0, Ordering::SeqCst);
    let mut c = config();
    c.corpus.roots = vec!["renamed-root".into()];
    engine(t.path(), c, calls.clone(), false, None)
        .update(&[])
        .unwrap();
    let after = store(t.path()).load_current().unwrap().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(after.chunks.len(), before.chunks.len());
    assert!(after
        .files
        .iter()
        .all(|f| f.path.starts_with("renamed-root/")));
    for chunk in &after.chunks {
        let old = before
            .chunks
            .iter()
            .find(|c| c.content_hash == chunk.content_hash)
            .unwrap();
        assert_eq!(after.embeddings[&chunk.id], before.embeddings[&old.id]);
    }
    println!("whole root docs -> renamed-root: files={}, embed calls=0, all vectors identical, old paths=0",after.files.len());
}
#[test]
fn narrowing_removes_chunks_vectors_and_retired_roots() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let calls = Arc::new(AtomicUsize::new(0));
    engine(t.path(), config(), calls.clone(), false, None)
        .update(&[])
        .unwrap();
    let mut c = config();
    c.indexing.ignore.push("docs/f0.md".into());
    let e = engine(t.path(), c, calls.clone(), false, None);
    let before = e.generation_info().unwrap().unwrap();
    e.update(&[]).unwrap();
    let db = rusqlite::Connection::open(t.path().join(".lorengine/index/light.sqlite")).unwrap();
    for sql in ["SELECT count(*) FROM chunks WHERE file_path='docs/f0.md'", "SELECT count(*) FROM vectors v JOIN chunks c ON c.id=v.chunk_id WHERE c.file_path='docs/f0.md'", "SELECT count(*) FROM files WHERE path='docs/f0.md'"] { assert_eq!(db.query_row(sql,[],|r|r.get::<_,u64>(0)).unwrap(),0); }
    let after = e.generation_info().unwrap().unwrap();
    assert!(after.chunk_count < before.chunk_count);
    let mut c = config();
    c.corpus.roots = vec!["missing-root".into()];
    let empty = engine(t.path(), c, calls, false, None)
        .update(&[])
        .unwrap()
        .unwrap();
    assert_eq!(empty.chunk_count, 0);
    println!(
        "narrowing: chunks {} -> {}; excluded path/chunks/vectors=0/0/0; retired root chunks={}",
        before.chunk_count, after.chunk_count, empty.chunk_count
    );
}
#[test]
fn subprocess_update_worker() {
    let Some(root) = std::env::var_os("T12_UPDATE_ROOT") else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    let marker = std::env::var_os("T12_SLOW_MARKER").map(std::path::PathBuf::from);
    let e = engine(
        &root,
        config(),
        Arc::new(AtomicUsize::new(0)),
        marker.is_some(),
        marker,
    );
    let start = Instant::now();
    let result = e.update(&[]).unwrap();
    println!(
        "subprocess update queued={} elapsed={:?}",
        result.is_none(),
        start.elapsed()
    );
    if std::env::var_os("T12_EXPECT_QUEUED").is_some() {
        assert!(result.is_none());
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
#[test]
fn concurrent_requests_queue_and_owner_drains_dirty_scope() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let marker = t.path().join("started");
    let exe = std::env::current_exe().unwrap();
    let mut first = Command::new(&exe)
        .args(["--exact", "subprocess_update_worker", "--nocapture"])
        .env("T12_UPDATE_ROOT", t.path())
        .env("T12_SLOW_MARKER", &marker)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    // The owner already enumerated: only the queued second pass can discover this file.
    fs::write(
        t.path().join("docs/late.md"),
        "# Late\nnew dirty scope token\n",
    )
    .unwrap();
    let second = Command::new(&exe)
        .args(["--exact", "subprocess_update_worker", "--nocapture"])
        .env("T12_UPDATE_ROOT", t.path())
        .env("T12_EXPECT_QUEUED", "1")
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    println!("second: {}", String::from_utf8_lossy(&second.stdout));
    assert!(first.wait().unwrap().success());
    let mut output = String::new();
    use std::io::Read;
    first
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    println!("first: {output}");
    assert!(store(t.path())
        .load_current()
        .unwrap()
        .unwrap()
        .files
        .iter()
        .any(|f| f.path == "docs/late.md"));
    println!("dirty pass drained: late file present, first child reaped");
}
#[test]
fn nanosecond_stat_change_and_touch_reuse() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let calls = Arc::new(AtomicUsize::new(0));
    let e = engine(t.path(), config(), calls.clone(), false, None);
    e.update(&[]).unwrap();
    calls.store(0, Ordering::SeqCst);
    let p = t.path().join("docs/f0.md");
    let bytes = fs::read(&p).unwrap();
    fs::write(&p, &bytes).unwrap();
    let touched = e.update(&[]).unwrap().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(touched.cost.chunks_embedded, 0);
    println!("changed stat, identical content: 0 embed calls");
}
#[test]
fn now_list_only_keeps_path_without_content_or_vectors() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    fs::write(root.join("AGENTS.md"), "synthetic workspace guidance").unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut c = config();
    c.corpus.roots = vec!["AGENTS.md".into()];
    engine(root, c.clone(), calls.clone(), false, None)
        .update(&[])
        .unwrap();
    // Existing public policy classifies synthetic home guidance as metadata-only.
    let manifest = root.join("manifest.json");
    fs::write(&manifest, r#"{"roots":["01_governance"],"projects":{}}"#).unwrap();
    c.indexing.policy_v2 = true;
    c.indexing.policy_v2_namespace_root = Some(root.to_path_buf());
    c.indexing.namespace_manifest = Some(manifest);
    let policy = root.join("list-policy.toml");
    fs::write(
        &policy,
        r#"schema="lorengine.policy/v3"
[engine]
default="never"
max_embed_bytes=1048576
[[rule]]
id="fixture-list-guidance"
action="list_only"
side="working"
place="home:AGENTS.md"
reason="Keep the path without its content."
"#,
    )
    .unwrap();
    c.indexing.policy_file = Some(policy);
    let e = engine(root, c, calls, false, None);
    e.update(&[]).unwrap();
    let g = store(root).load_current().unwrap().unwrap();
    assert_eq!(g.files.len(), 1);
    assert_eq!(g.chunks.len(), 0);
    assert_eq!(g.embeddings.len(), 0);
    assert!(g
        .files
        .iter()
        .all(|f| f.content_hash.is_empty() && f.chunk_ids.is_empty()));
    println!("now list-only: 1 path record, 0 chunks, 0 vectors, content hash absent (not read)");
}

#[test]
fn hard_stopped_update_does_not_leave_embedder_alive() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let script = t.path().join("slow.sh");
    let marker = t.path().join("child.pid");
    fs::write(
        &script,
        "#!/bin/sh\necho $$ > \"$1\"\nexec /usr/bin/sleep 30\n",
    )
    .unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut parent = Command::new(exe)
        .args(["--exact", "hard_stop_parent_worker", "--nocapture"])
        .env("T12_HARD_ROOT", t.path())
        .env("T12_HARD_SCRIPT", &script)
        .env("T12_HARD_MARKER", &marker)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.exists() {
        if Instant::now() > deadline {
            parent.kill().unwrap();
            parent.wait().unwrap();
            panic!("fixture child never started");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let pid = fs::read_to_string(&marker)
        .unwrap()
        .trim()
        .parse::<u32>()
        .unwrap();
    parent.kill().unwrap();
    parent.wait().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let alive = fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "));
    // Clean up only the fixture child this test started, even on the failing base path.
    if alive {
        assert!(Command::new("/usr/bin/kill")
            .args(["-KILL", "--", &pid.to_string()])
            .status()
            .unwrap()
            .success());
    }
    println!("hard-stop fixture: child_alive_after_parent={alive}; own fixture cleaned up");
    assert!(
        !alive,
        "embedder survived parent; repair belongs in T11-owned spawn path"
    );
}
#[test]
fn hard_stop_parent_worker() {
    let Some(root) = std::env::var_os("T12_HARD_ROOT") else {
        return;
    };
    let mut c = config();
    c.embedding.backend = EmbeddingBackendKind::Command;
    c.embedding.command = vec![
        "/bin/sh".into(),
        std::env::var("T12_HARD_SCRIPT").unwrap(),
        std::env::var("T12_HARD_MARKER").unwrap(),
    ];
    Engine::open(std::path::PathBuf::from(root), c)
        .unwrap()
        .update(&[])
        .unwrap();
}
#[test]
fn failed_second_checkpoint_resumes_only_uncommitted_files() {
    struct Fail {
        inner: HashingEmbedder,
        batches: AtomicUsize,
    }
    impl Embedder for Fail {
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
            if self.batches.fetch_add(1, Ordering::SeqCst) >= 8 {
                return Err(lorengine::Error::Embedding(
                    "fixture second checkpoint failure".into(),
                ));
            }
            self.inner.embed_batch(texts)
        }
    }
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    fs::create_dir(root.join("docs")).unwrap();
    for i in 0..258 {
        fs::write(
            root.join(format!("docs/f{i:03}.md")),
            format!("unique checkpoint file {i}\n"),
        )
        .unwrap();
    }
    let mut c = config();
    c.embedding.batch_size = 32;
    let inner = HashingEmbedder::new(c.embedding.dimensions, c.embedding.model_id.clone());
    let e = Engine::open_with_embedder(
        root,
        c.clone(),
        Box::new(Fail {
            inner,
            batches: AtomicUsize::new(0),
        }),
    )
    .unwrap();
    assert!(e.update(&[]).is_err());
    let partial = store(root).light_manifest().unwrap().unwrap();
    assert_eq!(partial.file_count, 256);
    assert_eq!(partial.cost.files_embedded, 256);
    let count = Arc::new(AtomicUsize::new(0));
    let e = engine(root, c, count.clone(), false, None);
    let complete = e.update(&[]).unwrap().unwrap();
    assert_eq!(complete.file_count, 258);
    assert_eq!(count.load(Ordering::SeqCst), 2);
    println!(
        "failed second checkpoint: 256 files durable; resume embedded 2/258; dirty queue recovered"
    );
}
#[test]
fn changed_model_rebuilds_without_mixing_dimensions() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let calls = Arc::new(AtomicUsize::new(0));
    engine(t.path(), config(), calls.clone(), false, None)
        .update(&[])
        .unwrap();
    calls.store(0, Ordering::SeqCst);
    let mut c = config();
    c.embedding.dimensions = 64;
    c.embedding.model_id = "fixture-new-model".into();
    let manifest = engine(t.path(), c, calls.clone(), false, None)
        .update(&[])
        .unwrap()
        .unwrap();
    assert_eq!(manifest.embedding_dimensions, 64);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(store(t.path())
        .load_current()
        .unwrap()
        .unwrap()
        .embeddings
        .values()
        .all(|v| v.len() == 64));
    println!("model changed: all 3 files rebuilt; no mixed vectors");
}
#[test]
fn cli_checkpoint_exits_and_daemon_startup_does_not_index() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    fixture(root);
    let mut c = config();
    c.indexing.auto_index = true;
    fs::write(root.join(".lorengine.toml"), toml::to_string(&c).unwrap()).unwrap();
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_lorengd"))
        .args(["--project", root.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let socket = c.socket_path(root);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !socket.exists() {
        if Instant::now() > deadline {
            daemon.kill().unwrap();
            daemon.wait().unwrap();
            panic!("fixture daemon did not bind");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let no_index = !root.join(".lorengine/index/light.sqlite").exists();
    let inotify = fs::read_dir(format!("/proc/{}/fdinfo", daemon.id()))
        .unwrap()
        .filter_map(|e| e.ok())
        .any(|e| {
            fs::read_to_string(e.path())
                .unwrap_or_default()
                .contains("inotify")
        });
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    assert!(
        no_index,
        "auto_index must not turn opening a daemon into a checkpoint"
    );
    assert!(!inotify);
    let start = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_lorengine"))
        .args(["--project", root.to_str().unwrap(), "update", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let m: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(m["file_count"], 3);
    assert!(m["cost"]["peak_resident_bytes"].as_u64().unwrap() > 0);
    println!("daemon auto_index=true: no index, 0 inotify fds; CLI update exited {:?}, 3 files, child reaped",start.elapsed());
}
