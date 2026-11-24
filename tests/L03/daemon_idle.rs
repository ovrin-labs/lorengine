//! Owned fixture daemons only: idle expiry, active clients, and engine work.
use super::*;
use crate::{
    config::{Config, EmbeddingBackendKind},
    embedder::{Embedder, HashingEmbedder},
    types::ModelStatus,
};
use std::sync::{mpsc, Mutex};

fn fixture() -> (tempfile::TempDir, Config) {
    let root = tempfile::tempdir().unwrap();
    service_state::unlock(root.path()).unwrap();
    let mut config = Config::default();
    config.embedding.backend = EmbeddingBackendKind::Hashing;
    config.daemon.client_timeout_seconds = 2;
    (root, config)
}
fn wait_socket(socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !socket.exists() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
}
fn wait_exit(worker: thread::JoinHandle<Result<()>>) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !worker.is_finished() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    worker.join().unwrap().unwrap();
}
#[test]
fn unused_daemon_exits_removes_socket_and_records_reason() {
    let (root, config) = fixture();
    let socket = config.socket_path(root.path());
    let log = root.path().join("idle.log");
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(fs::File::create(&log).unwrap())
        .finish();
    let engine = Arc::new(Engine::open(root.path(), config).unwrap());
    let worker = thread::spawn(move || {
        tracing::subscriber::with_default(subscriber, || {
            run_with_idle_timeout(engine, Duration::from_millis(80))
        })
    });
    wait_socket(&socket);
    wait_exit(worker);
    assert!(!socket.exists());
    let log = fs::read_to_string(log).unwrap();
    assert!(log.contains("no_clients_or_work"), "{log}");
    assert!(log.contains("idle_timeout_ms=80"), "{log}");
}
#[test]
fn client_keeps_daemon_alive_and_idle_grace_starts_after_disconnect() {
    let (root, config) = fixture();
    let socket = config.socket_path(root.path());
    let engine = Arc::new(Engine::open(root.path(), config).unwrap());
    let worker = thread::spawn(move || run_with_idle_timeout(engine, Duration::from_millis(80)));
    wait_socket(&socket);
    let client = UnixStream::connect(&socket).unwrap();
    thread::sleep(Duration::from_millis(160));
    assert!(!worker.is_finished());
    assert!(socket.exists());
    drop(client);
    thread::sleep(Duration::from_millis(35));
    assert!(
        !worker.is_finished(),
        "disconnect must start a fresh idle grace period"
    );
    wait_exit(worker);
    assert!(!socket.exists());
}
struct Blocking {
    inner: HashingEmbedder,
    entered: mpsc::SyncSender<()>,
    released: Mutex<mpsc::Receiver<()>>,
}
impl Embedder for Blocking {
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
        self.entered
            .send(())
            .map_err(|_| Error::Embedding("fixture observer ended".into()))?;
        self.released
            .lock()
            .map_err(|_| Error::Embedding("fixture release poisoned".into()))?
            .recv()
            .map_err(|_| Error::Embedding("fixture release ended".into()))?;
        self.inner.embed_batch(texts)
    }
}
#[test]
fn active_engine_work_without_a_client_defers_idle_exit_until_finished() {
    let (root, config) = fixture();
    let source = root.path().join("note.md");
    fs::write(&source, "# Source\nPlanted source text.\n").unwrap();
    let socket = config.socket_path(root.path());
    let (entered, observed) = mpsc::sync_channel(1);
    let (release, released) = mpsc::channel();
    let inner = HashingEmbedder::new(
        config.embedding.dimensions,
        config.embedding.model_id.clone(),
    );
    let engine = Arc::new(
        Engine::open_with_embedder(
            root.path(),
            config,
            Box::new(Blocking {
                inner,
                entered,
                released: Mutex::new(released),
            }),
        )
        .unwrap(),
    );
    let owned = Arc::clone(&engine);
    let job = thread::spawn(move || owned.index_path(&source));
    observed.recv_timeout(Duration::from_secs(3)).unwrap();
    let owned = Arc::clone(&engine);
    let worker = thread::spawn(move || run_with_idle_timeout(owned, Duration::from_millis(80)));
    wait_socket(&socket);
    thread::sleep(Duration::from_millis(160));
    assert!(!worker.is_finished());
    assert!(engine.active_job_receipt().unwrap().is_some());
    release.send(()).unwrap();
    job.join().unwrap().unwrap();
    thread::sleep(Duration::from_millis(35));
    assert!(
        !worker.is_finished(),
        "work completion must start a fresh idle grace period"
    );
    wait_exit(worker);
    assert!(!socket.exists());
}
