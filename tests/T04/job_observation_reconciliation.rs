//! Guarded engine terminal-receipt regression; no semantic or daemon acceptance.
use super::*;
use crate::types::JobState;

fn fixture() -> (tempfile::TempDir, Engine) {
    let root = tempfile::Builder::new()
        .prefix("t04-job-seam-")
        .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())
        .unwrap();
    std::fs::create_dir(root.path().join("notes")).unwrap();
    std::fs::write(
        root.path().join("notes/intent.md"),
        "# Intent\nPreserve exact evidence.\n",
    )
    .unwrap();
    service_state::unlock(root.path()).unwrap();
    let mut config = Config::default();
    config.corpus.roots = vec!["notes".into()];
    config.embedding.dimensions = 64;
    let engine = Engine::open(root.path(), config).unwrap();
    engine.sync().unwrap();
    (root, engine)
}

#[test]
fn completed_receipt_follows_successful_guarded_commit_with_exact_generation_and_eviction() {
    let (_root, engine) = fixture();
    let operation = engine.begin_mutation("reembed").unwrap();
    let first_id = operation.job_id.clone();
    let generation = engine.store.load_current().unwrap().unwrap();
    let manifest = engine
        .commit(
            &operation,
            generation.files,
            generation.chunks,
            generation.embeddings,
        )
        .unwrap();
    assert_eq!(
        engine.job_receipt(&first_id).unwrap().state,
        JobState::Running
    );
    drop(operation);
    assert!(engine.active_job_receipt().unwrap().is_none());
    let receipt = engine.job_receipt(&first_id).unwrap();
    assert_eq!(receipt.state, JobState::Completed);
    assert_eq!(
        receipt.generation_id.as_deref(),
        Some(manifest.generation_id.as_str())
    );
    let next = engine.begin_mutation("reembed").unwrap();
    assert_eq!(engine.job_receipt(&first_id).unwrap(), receipt);
    let next_id = next.job_id.clone();
    let generation = engine.store.load_current().unwrap().unwrap();
    let second = engine
        .commit(
            &next,
            generation.files,
            generation.chunks,
            generation.embeddings,
        )
        .unwrap();
    drop(next);
    assert_eq!(
        engine.job_receipt(&first_id).unwrap_err().public_class(),
        "invalid_input"
    );
    assert_eq!(
        engine.job_receipt(&next_id).unwrap().generation_id,
        Some(second.generation_id.clone())
    );
    println!(
        "T04_JOB_COMPLETED {}",
        serde_json::json!({"first":receipt,"second_generation":second.generation_id,"old_id_evicted":true})
    );
}

#[test]
fn store_commit_failure_never_certifies_completion() {
    let (_root, engine) = fixture();
    let prior = engine.generation_info().unwrap().unwrap();
    let operation = engine.begin_mutation("reembed").unwrap();
    let id = operation.job_id.clone();
    let mut generation = engine.store.load_current().unwrap().unwrap();
    generation.chunks[0]
        .content
        .push_str("invalid controlled content digest");
    assert_eq!(
        engine
            .commit(
                &operation,
                generation.files,
                generation.chunks,
                generation.embeddings
            )
            .unwrap_err()
            .public_class(),
        "storage_error"
    );
    drop(operation);
    let receipt = engine.job_receipt(&id).unwrap();
    assert_eq!(receipt.state, JobState::Interrupted);
    assert!(receipt.generation_id.is_none());
    assert_eq!(
        engine.generation_info().unwrap().unwrap().generation_id,
        prior.generation_id
    );
    println!(
        "T04_JOB_FAILED_STORE {}",
        serde_json::to_string(&receipt).unwrap()
    );
}

#[test]
fn accepted_cancellation_is_terminal_only_at_checkpoint_without_publication() {
    let (_root, engine) = fixture();
    let prior = engine.generation_info().unwrap().unwrap();
    let ids = engine.generation_ids().unwrap();
    let operation = engine.begin_mutation("reembed").unwrap();
    let id = operation.job_id.clone();
    let ack = engine.cancel_job(&id).unwrap();
    assert_eq!(ack.state, JobState::Running);
    let generation = engine.store.load_current().unwrap().unwrap();
    assert_eq!(
        engine
            .commit(
                &operation,
                generation.files,
                generation.chunks,
                generation.embeddings
            )
            .unwrap_err()
            .public_class(),
        "job_cancelled"
    );
    drop(operation);
    let receipt = engine.job_receipt(&id).unwrap();
    assert_eq!(receipt.state, JobState::Cancelled);
    assert!(receipt.generation_id.is_none());
    assert_eq!(
        engine.generation_info().unwrap().unwrap().generation_id,
        prior.generation_id
    );
    assert_eq!(engine.generation_ids().unwrap(), ids);
    println!(
        "T04_JOB_CANCELLED {}",
        serde_json::json!({"ack":ack,"terminal":receipt,"publication":false})
    );
}

struct CountingEmbedder {
    identity: String,
    dimensions: usize,
    calls: Arc<AtomicU64>,
}
impl Embedder for CountingEmbedder {
    fn identity(&self) -> String {
        self.identity.clone()
    }
    fn dimensions(&self) -> usize {
        self.dimensions
    }
    fn embed_batch(&self, _: &[String]) -> Result<Vec<Vec<f32>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(Error::Embedding("instrumented backend must not run".into()))
    }
}
#[test]
fn terminal_job_observation_preserves_model_dimension_and_preprocessing_no_inference_guards() {
    let (_root, mut engine) = fixture();
    let prior = engine.generation_info().unwrap().unwrap();
    let ids = engine.generation_ids().unwrap();
    let calls = Arc::new(AtomicU64::new(0));
    for (identity, dimensions) in [
        ("other-model", 64),
        (prior.model_identity.as_str(), 128),
        ("model/preprocessing-v2", 64),
    ] {
        engine.embedder = Box::new(CountingEmbedder {
            identity: identity.into(),
            dimensions,
            calls: Arc::clone(&calls),
        });
        assert_eq!(
            engine
                .query("intent", QueryOptions::default())
                .unwrap_err()
                .public_class(),
            "embedding_failed"
        );
        assert_eq!(
            engine
                .index_path(Path::new("notes/intent.md"))
                .unwrap_err()
                .public_class(),
            "embedding_failed"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            engine.generation_info().unwrap().unwrap().generation_id,
            prior.generation_id
        );
        assert_eq!(engine.generation_ids().unwrap(), ids);
        let receipt = engine.recent_job.lock().unwrap().clone().unwrap();
        assert_eq!(receipt.state, JobState::Interrupted);
        assert!(receipt.generation_id.is_none());
        println!(
            "T04_JOB_GUARD {}",
            serde_json::json!({"selected_identity":identity,"selected_dimensions":dimensions,"backend_calls":0,"published":false,"terminal":receipt})
        );
    }
}

#[test]
fn selected_v4_profile_explicitly_refuses_prune_cancellation() {
    let (_root, engine) = fixture();
    let prior = engine.generation_info().unwrap().unwrap().generation_id;
    let ids = engine.generation_ids().unwrap();
    let operation = engine.begin_mutation("prune").unwrap();
    let id = operation.job_id.clone();
    let error = engine.cancel_job(&id).unwrap_err();
    assert_eq!(error.public_class(), "unsupported_capability");
    assert!(!operation.cancelled.load(Ordering::Acquire));
    assert_eq!(engine.job_receipt(&id).unwrap().state, JobState::Running);
    drop(operation);
    assert_eq!(
        engine.generation_info().unwrap().unwrap().generation_id,
        prior
    );
    assert_eq!(engine.generation_ids().unwrap(), ids);
    println!(
        "T04_JOB_PRUNE_PROFILE {}",
        serde_json::json!({"cancellation_class":error.public_class(),"cancellation_token":false,"destructive_apply_prune_claimed":false})
    );
}
