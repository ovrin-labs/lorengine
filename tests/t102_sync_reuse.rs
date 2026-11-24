use lorengine::{
    config::{Config, EmbeddingBackendKind},
    embedder::{Embedder, HashingEmbedder},
    engine::Engine,
    types::ModelStatus,
    Error, Result,
};
use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

struct Counting {
    inner: HashingEmbedder,
    count: Arc<AtomicUsize>,
    preprocessing: Option<String>,
}
impl Embedder for Counting {
    fn identity(&self) -> String {
        self.inner.identity()
    }
    fn dimensions(&self) -> usize {
        self.inner.dimensions()
    }
    fn status(&self) -> ModelStatus {
        let mut status = self.inner.status();
        if let Some(profile) = &self.preprocessing {
            status.preprocessing_identity = Some(profile.clone());
        }
        status
    }
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.count.fetch_add(texts.len(), Ordering::SeqCst);
        self.inner.embed_batch(texts)
    }
}
fn open(path: &Path, config: Config, count: Arc<AtomicUsize>) -> Engine {
    let inner = HashingEmbedder::new(
        config.embedding.dimensions,
        config.embedding.model_id.clone(),
    );
    Engine::open_with_embedder(
        path,
        config,
        Box::new(Counting {
            inner,
            count,
            preprocessing: None,
        }),
    )
    .unwrap()
}
fn receipt(engine: &Engine) -> lorengine::types::JobReceipt {
    engine.recent_job_receipt().unwrap().unwrap()
}
#[test]
fn sync_reuses_only_compatible_unchanged_chunks_and_guards_preserve_generation() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("docs")).unwrap();
    fs::write(
        temp.path().join("docs/a.md"),
        "# First\nOriginal alpha material.\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("docs/b.md"),
        "# Second\nUnchanged beta material.\n",
    )
    .unwrap();
    let mut config = Config::default();
    config.embedding.backend = EmbeddingBackendKind::Hashing;
    config.corpus.roots = vec!["docs".into()];
    let count = Arc::new(AtomicUsize::new(0));
    let engine = open(temp.path(), config.clone(), count.clone());
    let first = engine.sync().unwrap();
    assert!(first.chunk_count >= 2);
    assert_eq!(count.swap(0, Ordering::SeqCst), first.chunk_count as usize);
    engine.sync().unwrap();
    assert_eq!(count.swap(0, Ordering::SeqCst), 0);
    let r = receipt(&engine);
    assert_eq!(r.embedded, 0);
    assert_eq!(r.reused, first.chunk_count);
    println!("unchanged: embedded=0 reused={}", r.reused);
    fs::write(
        temp.path().join("docs/a.md"),
        "# First revised\nChanged alpha material and new evidence.\n",
    )
    .unwrap();
    let changed_chunks =
        lorengine::indexer::prepare(temp.path(), &config, &[temp.path().join("docs/a.md")])
            .unwrap()
            .chunks
            .len();
    let edited = engine.sync().unwrap();
    assert_eq!(count.swap(0, Ordering::SeqCst), changed_chunks);
    let r = receipt(&engine);
    assert_eq!(r.embedded, changed_chunks as u64);
    assert_eq!(r.reused, edited.chunk_count - changed_chunks as u64);
    println!(
        "one-file edit: embedded={} reused={} chunks of the edited file={changed_chunks}",
        r.embedded, r.reused
    );
    let mut changed_model = config.clone();
    changed_model.embedding.model_id = "t102-new-model".into();
    let model_engine = open(temp.path(), changed_model, count.clone());
    let model_generation = model_engine.sync().unwrap();
    assert_eq!(
        count.swap(0, Ordering::SeqCst),
        model_generation.chunk_count as usize
    );
    let r = receipt(&model_engine);
    assert_eq!(r.reused, 0);
    println!("changed model_id: embedded={} reused=0", r.embedded);
    let before = serde_json::to_value(model_engine.generation_info().unwrap()).unwrap();
    let mut cap_config = config.clone();
    cap_config.indexing.max_files_per_job = 1;
    // NUL bytes would cause an omission if read. The preflight must refuse first.
    fs::write(temp.path().join("docs/a.md"), b"\0unreadable content").unwrap();
    let cap_engine = open(temp.path(), cap_config.clone(), count.clone());
    assert!(matches!(cap_engine.sync(), Err(Error::Config(_))));
    assert!(matches!(
        lorengine::indexer::prepare(temp.path(), &cap_config, &[temp.path().join("docs")]),
        Err(Error::Config(_))
    ));
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert_eq!(
        serde_json::to_value(cap_engine.generation_info().unwrap()).unwrap(),
        before
    );
    println!("cap: Config error before read; generation unchanged");
    assert!(matches!(
        model_engine.index_path(Path::new("/etc")),
        Err(Error::PathOutsideRoot(_))
    ));
    assert_eq!(
        serde_json::to_value(model_engine.generation_info().unwrap()).unwrap(),
        before
    );
    println!("scope: PathOutsideRoot; generation unchanged");
}

#[test]
fn hash_and_preprocessing_changes_and_legacy_metadata_disable_reuse() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("docs")).unwrap();
    fs::write(
        temp.path().join("docs/a.md"),
        "# Pinned\nStable document.\n",
    )
    .unwrap();
    let mut config = Config::default();
    config.embedding.backend = EmbeddingBackendKind::Hashing;
    config.corpus.roots = vec!["docs".into()];
    let count = Arc::new(AtomicUsize::new(0));
    let initial = open(temp.path(), config.clone(), count.clone())
        .sync()
        .unwrap();
    count.store(0, Ordering::SeqCst);
    config.embedding.command_blake3 = Some("a".repeat(64));
    let command = open(temp.path(), config.clone(), count.clone());
    command.sync().unwrap();
    assert_eq!(
        count.swap(0, Ordering::SeqCst),
        initial.chunk_count as usize
    );
    assert_eq!(receipt(&command).reused, 0);
    command.sync().unwrap();
    assert_eq!(count.swap(0, Ordering::SeqCst), 0);
    let model_path = temp.path().join("model-pin.dat");
    fs::write(&model_path, b"pin test; no inference").unwrap();
    config.embedding.model_path = Some(model_path);
    config.embedding.model_blake3 =
        Some(blake3::hash(b"pin test; no inference").to_hex().to_string());
    let model = open(temp.path(), config.clone(), count.clone());
    model.sync().unwrap();
    assert_eq!(
        count.swap(0, Ordering::SeqCst),
        initial.chunk_count as usize
    );
    assert_eq!(receipt(&model).reused, 0);
    let inner = HashingEmbedder::new(
        config.embedding.dimensions,
        config.embedding.model_id.clone(),
    );
    let profile = Engine::open_with_embedder(
        temp.path(),
        config.clone(),
        Box::new(Counting {
            inner,
            count: count.clone(),
            preprocessing: Some("t102-profile-v2".into()),
        }),
    )
    .unwrap();
    profile.sync().unwrap();
    assert_eq!(
        count.swap(0, Ordering::SeqCst),
        initial.chunk_count as usize
    );
    assert_eq!(receipt(&profile).reused, 0);
    profile.sync().unwrap();
    assert_eq!(count.swap(0, Ordering::SeqCst), 0);
    let store = lorengine::store::Store::new(temp.path());
    let current = store.load_current().unwrap().unwrap();
    // The legacy API has no compatibility pins. It must never claim safe reuse.
    store
        .commit(
            current.files,
            current.chunks,
            current.embeddings,
            current.manifest.model_identity,
            current.manifest.embedding_dimensions,
        )
        .unwrap();
    profile.sync().unwrap();
    assert_eq!(
        count.swap(0, Ordering::SeqCst),
        initial.chunk_count as usize
    );
    assert_eq!(receipt(&profile).reused, 0);
    config.embedding.preprocessing_identity = Some("configured-profile-v3".into());
    let configured = open(temp.path(), config, count.clone());
    configured.sync().unwrap();
    assert_eq!(
        count.swap(0, Ordering::SeqCst),
        initial.chunk_count as usize
    );
    assert_eq!(receipt(&configured).reused, 0);
    configured.sync().unwrap();
    assert_eq!(count.swap(0, Ordering::SeqCst), 0);
    println!("compatibility: command_blake3, model_blake3, effective/configured preprocessing and legacy metadata gates pass");
}
