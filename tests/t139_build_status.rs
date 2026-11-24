//! T139: a light-store full build with committed checkpoints but no final publication reads as building.
use lorengine::{
    config::{Config, EmbeddingBackendKind},
    embedder::{Embedder, HashingEmbedder},
    engine::Engine,
    store::Store,
    types::{BuildProgress, ModelStatus},
    Error, Result,
};
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

/// Hashing embedder that stops the job (error) after `fail_after` batches.
struct Stopping {
    inner: HashingEmbedder,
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
            return Err(Error::Embedding("t139 stop mid-build".into()));
        }
        self.inner.embed_batch(texts)
    }
}
fn engine(root: &Path, fail_after: usize) -> Engine {
    let mut c = Config::default();
    c.embedding.backend = EmbeddingBackendKind::Hashing;
    c.corpus.roots = vec!["docs".into()];
    c.indexing.store = "light".into();
    c.indexing.checkpoint_files = 5;
    c.embedding.batch_size = 4;
    let inner = HashingEmbedder::new(c.embedding.dimensions, c.embedding.model_id.clone());
    Engine::open_with_embedder(
        root,
        c,
        Box::new(Stopping {
            inner,
            batches: AtomicUsize::new(0),
            fail_after,
        }),
    )
    .unwrap()
}

#[test]
fn t139_stopped_light_build_reads_building_until_published() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..40 {
        fs::create_dir_all(dir.path().join("docs")).unwrap();
        fs::write(
            dir.path().join(format!("docs/f{i:02}.md")),
            format!("# File {i}\nbuild token{i}.\n\n## More\nsection {i}.\n"),
        )
        .unwrap();
    }
    engine(dir.path(), 7).sync().unwrap_err();
    let root = fs::canonicalize(dir.path()).unwrap();
    // Engine (daemon/CLI) and configless reader (client observation behind status and the TUI) agree.
    for status in [
        engine(dir.path(), usize::MAX).status().unwrap(),
        Store::new(&root).status().unwrap(),
    ] {
        assert_eq!(status.pipeline_status, "building", "{status:?}");
        assert!(!status.queryable, "not ready while unpublished");
        let build = status.build.clone().expect("committed/planned counts");
        assert_eq!(build.planned_files, 40);
        assert!(
            build.committed_files > 0
                && build.committed_files < 40
                && build.committed_files % 5 == 0,
            "{build:?}"
        );
        assert_eq!(build.committed_files, status.file_count);
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["build"]["planned_files"], 40);
    }
    engine(dir.path(), usize::MAX).sync().unwrap();
    for status in [
        engine(dir.path(), usize::MAX).status().unwrap(),
        Store::new(&root).status().unwrap(),
    ] {
        assert_eq!(
            (
                status.pipeline_status.as_str(),
                status.queryable,
                status.build.clone()
            ),
            ("ready", true, None::<BuildProgress>)
        );
        assert_eq!(status.file_count, 40);
        assert!(
            serde_json::to_value(&status)
                .unwrap()
                .get("build")
                .is_none(),
            "field absent when not building"
        );
    }
}
