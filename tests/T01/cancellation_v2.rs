//! Component cancellation evidence with controlled blocking embedder; no model proof.
use super::*;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;
use tempfile::TempDir;

struct BlockingEmbedder {
    entered: Sender<usize>,
    release: Mutex<Receiver<()>>,
    calls: AtomicU64,
    fail: bool,
}
impl Embedder for BlockingEmbedder {
    fn identity(&self) -> String {
        "lorengine-hashing-v1".into()
    }
    fn dimensions(&self) -> usize {
        64
    }
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.send(texts.len()).unwrap();
        self.release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        if self.fail {
            return Err(Error::Embedding("controlled backend failure".into()));
        }
        Ok(texts.iter().map(|_| vec![1.0; 64]).collect())
    }
}
fn fixture() -> (TempDir, Engine) {
    let root = tempfile::Builder::new()
        .prefix("cancellation-v2-")
        .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())
        .unwrap();
    std::fs::create_dir(root.path().join("notes")).unwrap();
    for i in 0..3 {
        std::fs::write(
            root.path().join(format!("notes/{i}.md")),
            format!("# Note {i}\nBounded independent fixture {i}.\n"),
        )
        .unwrap();
    }
    service_state::unlock(root.path()).unwrap();
    let mut config = Config::default();
    config.indexing.store = "json".into();
    config.corpus.roots = vec!["notes".into()];
    config.embedding.dimensions = 64;
    config.embedding.batch_size = 1;
    let engine = Engine::open(root.path(), config).unwrap();
    engine.sync().unwrap();
    (root, engine)
}
fn block(engine: &mut Engine, fail: bool) -> (Receiver<usize>, Sender<()>) {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    engine.embedder = Box::new(BlockingEmbedder {
        entered: entered_tx,
        release: Mutex::new(release_rx),
        calls: AtomicU64::new(0),
        fail,
    });
    (entered_rx, release_tx)
}
fn index_snapshot(root: &Path) -> BTreeMap<PathBuf, String> {
    fn walk(root: &Path, p: &Path, out: &mut BTreeMap<PathBuf, String>) {
        for e in std::fs::read_dir(p).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                out.insert(
                    p.strip_prefix(root).unwrap().into(),
                    blake3::hash(&std::fs::read(&p).unwrap())
                        .to_hex()
                        .to_string(),
                );
            }
        }
    }
    let root = root.join(".lorengine/index");
    let mut result = BTreeMap::new();
    walk(&root, &root, &mut result);
    result
}
#[test]
fn cancel_inflight_each_mutation_preserves_every_generation_byte_and_unique_job_identity() {
    for operation in ["sync", "index", "reembed"] {
        let (root, mut engine) = fixture();
        let before = index_snapshot(root.path());
        let (entered, release) = block(&mut engine, false);
        let engine = Arc::new(engine);
        let worker = Arc::clone(&engine);
        let thread = std::thread::spawn(move || match operation {
            "sync" => worker.sync(),
            "index" => worker.index_path(&worker.project_root().join("notes")),
            _ => worker.reembed(),
        });
        assert_eq!(entered.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        let job = engine.active_job_receipt().unwrap().unwrap();
        assert_eq!(job.operation, operation);
        assert_eq!(
            engine.status().unwrap().active_job.as_deref(),
            Some(operation)
        );
        assert!(engine.cancel_job("wrong-job-id").is_err());
        let ack = engine.cancel_job(&job.job_id).unwrap();
        assert_eq!(ack.state, crate::types::JobState::Running);
        assert!(ack.reasons[0].contains("requested"));
        assert_eq!(engine.cancel_job(&job.job_id).unwrap().job_id, job.job_id);
        release.send(()).unwrap();
        match thread.join().unwrap().unwrap_err() {
            Error::JobCancelled(id) => assert_eq!(id, job.job_id),
            error => panic!("unexpected cancellation result: {error}"),
        }
        assert!(entered.try_recv().is_err()); // No next batch after acknowledged cancellation.
        assert_eq!(index_snapshot(root.path()), before);
        assert!(engine.active_job_receipt().unwrap().is_none());
        assert!(engine.cancel_job(&job.job_id).is_err());
        let worker = Arc::clone(&engine);
        let next = std::thread::spawn(move || worker.reembed());
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        let next_id = engine.active_job_receipt().unwrap().unwrap().job_id;
        assert_ne!(next_id, job.job_id);
        assert!(engine.cancel_job(&job.job_id).is_err());
        engine.cancel_job(&next_id).unwrap();
        release.send(()).unwrap();
        assert_eq!(
            next.join().unwrap().unwrap_err().public_class(),
            "job_cancelled"
        );
        assert_eq!(index_snapshot(root.path()), before);
    }
}
#[test]
fn cancellation_is_observed_even_when_the_inflight_backend_returns_an_error() {
    let (root, mut engine) = fixture();
    let before = index_snapshot(root.path());
    let (entered, release) = block(&mut engine, true);
    let engine = Arc::new(engine);
    let worker = Arc::clone(&engine);
    let thread = std::thread::spawn(move || worker.reembed());
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let job = engine.active_job_receipt().unwrap().unwrap();
    engine.cancel_job(&job.job_id).unwrap();
    release.send(()).unwrap();
    assert_eq!(
        thread.join().unwrap().unwrap_err().public_class(),
        "job_cancelled"
    );
    assert_eq!(index_snapshot(root.path()), before);
}
#[test]
fn uncancelled_batches_publish_and_publication_gate_refuses_late_cancellation() {
    let (root, mut engine) = fixture();
    let old = engine.generation_info().unwrap().unwrap().generation_id;
    let (entered, release) = block(&mut engine, false);
    let engine = Arc::new(engine);
    let worker = Arc::clone(&engine);
    let thread = std::thread::spawn(move || worker.reembed());
    for _ in 0..3 {
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        release.send(()).unwrap();
    }
    let generation = thread.join().unwrap().unwrap();
    assert_ne!(generation.generation_id, old);
    assert!(engine.active_job_receipt().unwrap().is_none());
    let op = engine.begin_mutation("reembed").unwrap();
    op.begin_publication().unwrap();
    let error = engine.cancel_job(&op.job_id).unwrap_err();
    assert!(error.to_string().contains("publication already started"));
    assert!(!op.cancelled.load(Ordering::Acquire));
    let current = engine.store.load_current().unwrap().unwrap();
    let published = engine
        .store
        .commit(
            current.files,
            current.chunks,
            current.embeddings,
            current.manifest.model_identity,
            current.manifest.embedding_dimensions,
        )
        .unwrap();
    assert_ne!(published.generation_id, generation.generation_id);
    drop(op);
    assert!(engine.active_job_receipt().unwrap().is_none());
    assert!(root.path().join(".lorengine/index/current").exists());
}
#[test]
fn cancellation_racing_actual_engine_commit_never_acknowledges_a_published_job() {
    for i in 0..16 {
        let (root, engine) = fixture();
        let before = index_snapshot(root.path());
        let engine = Arc::new(engine);
        let (job_tx, job_rx) = mpsc::channel();
        let gate = Arc::new(std::sync::Barrier::new(2));
        let worker = Arc::clone(&engine);
        let worker_gate = Arc::clone(&gate);
        let thread = std::thread::spawn(move || {
            let op = worker.begin_mutation("reembed").unwrap();
            job_tx.send(op.job_id.clone()).unwrap();
            let current = worker.store.load_current().unwrap().unwrap();
            worker_gate.wait();
            if i % 2 == 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
            worker.commit(&op, current.files, current.chunks, current.embeddings)
        });
        let id = job_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        gate.wait();
        if i % 2 == 1 {
            std::thread::sleep(Duration::from_millis(5));
        }
        let cancelled = engine.cancel_job(&id);
        let outcome = thread.join().unwrap();
        match cancelled {
            Ok(ack) => {
                assert_eq!(ack.state, crate::types::JobState::Running);
                assert_eq!(outcome.unwrap_err().public_class(), "job_cancelled");
                assert_eq!(index_snapshot(root.path()), before);
            }
            Err(_) => {
                assert!(outcome.is_ok());
                assert_ne!(index_snapshot(root.path()), before);
            }
        }
        assert!(engine.active_job_receipt().unwrap().is_none());
    }
}
