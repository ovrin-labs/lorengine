use super::*;
use crate::{
    config::{Config, EmbeddingBackendKind},
    protocol::{CancelJobRequest, ErrorResponse, ResponseEnvelope},
    types::{JobReceipt, JobState, StatusInfo},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Instant,
};
fn snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, path: &Path, out: &mut BTreeMap<String, String>) {
        for e in fs::read_dir(path).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(base, &p, out)
            } else {
                out.insert(
                    p.strip_prefix(base).unwrap().display().to_string(),
                    blake3::hash(&fs::read(p).unwrap()).to_hex().to_string(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}
fn roundtrip<T: serde::Serialize>(
    engine: Arc<Engine>,
    kind: RequestType,
    payload: &T,
) -> ResponseEnvelope {
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let worker =
        thread::spawn(move || serve_client(&engine, &AtomicBool::new(false), server).unwrap());
    let request = protocol::request(kind, payload).unwrap();
    protocol::write_frame(&mut client, &request, 16777216).unwrap();
    let response = protocol::read_frame(&mut client, 16777216).unwrap();
    worker.join().unwrap();
    response
}
fn error(response: ResponseEnvelope, class: &str) -> ErrorResponse {
    assert_eq!(response.status, "error");
    let e: ErrorResponse = protocol::decode_payload(&response.payload).unwrap();
    assert_eq!(e.class, class);
    e
}

fn active(engine: Arc<Engine>) -> Option<JobReceipt> {
    let response = roundtrip(
        engine,
        RequestType::ActiveJob,
        &protocol::ActiveJobRequest {},
    );
    assert_eq!(response.status, "ok");
    protocol::decode_payload(&response.payload).unwrap()
}
fn status_job(engine: Arc<Engine>, id: &str) -> JobReceipt {
    let response = roundtrip(
        engine,
        RequestType::JobStatus,
        &protocol::JobStatusRequest { job_id: id.into() },
    );
    assert_eq!(response.status, "ok");
    protocol::decode_payload(&response.payload).unwrap()
}
#[test]
fn actual_framed_cancel_bridge_preserves_unique_job_and_prior_generation() {
    let root = tempfile::Builder::new()
        .prefix("bridge-")
        .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())
        .unwrap();
    fs::create_dir(root.path().join("notes")).unwrap();
    for i in 0..3 {
        fs::write(
            root.path().join(format!("notes/{i}.md")),
            format!("# Intent {i}\nPreserve source originals and prior generations.\n"),
        )
        .unwrap();
    }
    service_state::unlock(root.path()).unwrap();
    let mut config = Config::default();
    config.indexing.store = "json".into();
    config.corpus.roots = vec![PathBuf::from("notes")];
    config.embedding.dimensions = 64;
    config.embedding.batch_size = 1;
    let initial = Engine::open(root.path(), config.clone())
        .unwrap()
        .sync()
        .unwrap();
    let before = snapshot(&root.path().join(".lorengine/index"));
    let corpus_before = snapshot(&root.path().join("notes"));
    let signal = root.path().join("private-control");
    fs::create_dir(&signal).unwrap();
    config.embedding.backend = EmbeddingBackendKind::Command;
    config.embedding.model_id = "bounded-private-control-only".into();
    config.embedding.command = vec![
        "/bin/sh".into(),
        format!("{}/tests/T07/blocking_embed.sh", env!("CARGO_MANIFEST_DIR")),
        signal.display().to_string(),
    ];
    let engine = Arc::new(Engine::open(root.path(), config).unwrap());
    let working = Arc::clone(&engine);
    let operation =
        thread::spawn(move || roundtrip(working, RequestType::Reembed, &serde_json::json!({})));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !signal.join("entered.json").exists() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    let observation = active(Arc::clone(&engine)).unwrap();
    assert_eq!(observation.operation, "reembed");
    assert_eq!(observation.state, JobState::Running);
    let readonly_before = snapshot(&root.path().join(".lorengine/index"));
    assert_eq!(
        status_job(Arc::clone(&engine), &observation.job_id).job_id,
        observation.job_id
    );
    error(
        roundtrip(
            Arc::clone(&engine),
            RequestType::JobStatus,
            &protocol::JobStatusRequest {
                job_id: "wrong".into(),
            },
        ),
        "invalid_input",
    );
    error(
        roundtrip(
            Arc::clone(&engine),
            RequestType::ActiveJob,
            &serde_json::json!({"unexpected":true}),
        ),
        "protocol_error",
    );
    error(
        roundtrip(
            Arc::clone(&engine),
            RequestType::JobStatus,
            &serde_json::json!({}),
        ),
        "protocol_error",
    );
    assert_eq!(
        snapshot(&root.path().join(".lorengine/index")),
        readonly_before
    );
    let status = roundtrip(
        Arc::clone(&engine),
        RequestType::Status,
        &serde_json::json!({}),
    );
    assert_eq!(status.status, "ok");
    let status: StatusInfo = protocol::decode_payload(&status.payload).unwrap();
    assert_eq!(status.active_job.as_deref(), Some("reembed"));
    // Existing StatusInfo remains the operation label; unique identity comes only
    // from the admitted Engine observation hook, never a fabricated wire field.
    let wrong = error(
        roundtrip(
            Arc::clone(&engine),
            RequestType::CancelJob,
            &CancelJobRequest {
                job_id: "wrong-id".into(),
            },
        ),
        "invalid_input",
    );
    assert_eq!(
        wrong.message,
        "unsupported or malformed input: unknown or completed job ID"
    );
    let ack = roundtrip(
        Arc::clone(&engine),
        RequestType::CancelJob,
        &CancelJobRequest {
            job_id: observation.job_id.clone(),
        },
    );
    assert_eq!(ack.status, "ok");
    let ack: JobReceipt = protocol::decode_payload(&ack.payload).unwrap();
    assert_eq!(ack.job_id, observation.job_id);
    assert_eq!(ack.state, JobState::Running);
    assert_eq!(
        status_job(Arc::clone(&engine), &observation.job_id).state,
        JobState::Running
    );
    assert!(ack.reasons.iter().any(|r| r.contains("requested")));
    let repeated = roundtrip(
        Arc::clone(&engine),
        RequestType::CancelJob,
        &CancelJobRequest {
            job_id: observation.job_id.clone(),
        },
    );
    let repeated: JobReceipt = protocol::decode_payload(&repeated.payload).unwrap();
    assert_eq!(repeated.job_id, observation.job_id);
    assert_eq!(snapshot(&root.path().join(".lorengine/index")), before);
    fs::write(signal.join("release"), b"explicit private helper release").unwrap();
    let terminal = operation.join().unwrap();
    let terminal = error(terminal, "job_cancelled");
    assert!(terminal.message.contains(&observation.job_id));
    assert!(active(Arc::clone(&engine)).is_none());
    let terminal_receipt = status_job(Arc::clone(&engine), &observation.job_id);
    assert_eq!(terminal_receipt.state, JobState::Cancelled);
    assert_eq!(terminal_receipt.job_id, observation.job_id);
    assert_eq!(
        engine.generation_info().unwrap().unwrap().generation_id,
        initial.generation_id
    );
    assert_eq!(
        fs::read_to_string(signal.join("calls.txt")).unwrap(),
        "batch\n"
    );
    let after = snapshot(&root.path().join(".lorengine/index"));
    assert_eq!(after, before);
    assert_eq!(snapshot(&root.path().join("notes")), corpus_before);
    error(
        roundtrip(
            Arc::clone(&engine),
            RequestType::CancelJob,
            &CancelJobRequest {
                job_id: observation.job_id.clone(),
            },
        ),
        "invalid_input",
    );
    error(
        roundtrip(
            Arc::clone(&engine),
            RequestType::CancelJob,
            &serde_json::json!({}),
        ),
        "protocol_error",
    );
    service_state::lock(root.path(), "private off proof").unwrap();
    error(
        roundtrip(
            Arc::clone(&engine),
            RequestType::CancelJob,
            &CancelJobRequest {
                job_id: observation.job_id.clone(),
            },
        ),
        "locked_off",
    );
    error(
        roundtrip(
            Arc::clone(&engine),
            RequestType::ActiveJob,
            &serde_json::json!({"unexpected":true}),
        ),
        "locked_off",
    );
    error(
        roundtrip(
            Arc::clone(&engine),
            RequestType::JobStatus,
            &serde_json::json!({}),
        ),
        "locked_off",
    );
    println!(
        "T05_BRIDGE_EVIDENCE {}",
        serde_json::json!({"initial_generation":initial.generation_id,"job_observation":observation,"status_active_job":status.active_job,"cancel_ack":ack,"terminal_error_class":terminal.class,"before_index_blake3":before,"after_index_blake3":after,"corpus_blake3":corpus_before,"backend_calls":1,"route":"UnixStream::pair actual serve_client framed MessagePack, no listening service","terminal_receipt":terminal_receipt,"remote_unique_job_route":"active_job / job_status exact frozen v4 contract"})
    );
}

#[test]
fn framed_cancellation_races_actual_mutation_terminal_response() {
    let mut cancelled = 0;
    let mut published = 0;
    let mut rows = Vec::new();
    for i in 0..16 {
        let root = tempfile::Builder::new()
            .prefix("remote-race-")
            .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())
            .unwrap();
        fs::create_dir(root.path().join("notes")).unwrap();
        for n in 0..3 {
            fs::write(
                root.path().join(format!("notes/{n}.md")),
                format!("# Intent {n}\nPreserve original generation.\n"),
            )
            .unwrap();
        }
        service_state::unlock(root.path()).unwrap();
        let mut config = Config::default();
        config.indexing.store = "json".into();
        config.corpus.roots = vec!["notes".into()];
        config.embedding.dimensions = 64;
        config.embedding.batch_size = 1;
        let initial = Engine::open(root.path(), config.clone())
            .unwrap()
            .sync()
            .unwrap();
        let before = snapshot(&root.path().join(".lorengine/index"));
        let corpus = snapshot(&root.path().join("notes"));
        let signal = root.path().join("private-control");
        fs::create_dir(&signal).unwrap();
        config.embedding.backend = EmbeddingBackendKind::Command;
        config.embedding.model_id = "bounded-private-control-only".into();
        config.embedding.command = vec![
            "/bin/sh".into(),
            format!("{}/tests/T07/blocking_embed.sh", env!("CARGO_MANIFEST_DIR")),
            signal.display().to_string(),
        ];
        let engine = Arc::new(Engine::open(root.path(), config).unwrap());
        let worker = Arc::clone(&engine);
        let mutation =
            thread::spawn(move || roundtrip(worker, RequestType::Reembed, &serde_json::json!({})));
        let deadline = Instant::now() + Duration::from_secs(3);
        while !signal.join("entered.json").exists() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        let job = active(Arc::clone(&engine)).unwrap();
        let gate = Arc::new(std::sync::Barrier::new(2));
        let release_gate = Arc::clone(&gate);
        let release_path = signal.join("release");
        let release = thread::spawn(move || {
            release_gate.wait();
            if i % 2 == 0 {
                thread::sleep(Duration::from_millis(30));
            }
            fs::write(release_path, b"explicit controlled release").unwrap();
        });
        gate.wait();
        if i % 2 == 1 {
            thread::sleep(Duration::from_millis(250));
        }
        let ack = roundtrip(
            Arc::clone(&engine),
            RequestType::CancelJob,
            &CancelJobRequest {
                job_id: job.job_id.clone(),
            },
        );
        release.join().unwrap();
        let terminal = mutation.join().unwrap();
        let after = snapshot(&root.path().join(".lorengine/index"));
        let terminal_status = status_job(Arc::clone(&engine), &job.job_id);
        if ack.status == "ok" {
            let receipt: JobReceipt = protocol::decode_payload(&ack.payload).unwrap();
            assert_eq!(receipt.job_id, job.job_id);
            assert_eq!(receipt.state, JobState::Running);
            let terminal = error(terminal, "job_cancelled");
            assert!(terminal.message.contains(&job.job_id));
            assert_eq!(terminal_status.state, JobState::Cancelled);
            assert_eq!(before, after);
            cancelled += 1;
            rows.push(serde_json::json!({"job_id":job.job_id,"ack":"running","terminal":"job_cancelled","terminal_receipt":terminal_status,"before":before,"after":after}));
        } else {
            let refusal = error(ack, "invalid_input");
            assert!(
                refusal.message.contains("publication already started")
                    || refusal.message.contains("unknown or completed job ID")
            );
            assert_eq!(terminal.status, "ok");
            let generation: crate::store::GenerationManifest =
                protocol::decode_payload(&terminal.payload).unwrap();
            assert_eq!(terminal_status.state, JobState::Completed);
            assert_eq!(
                terminal_status.generation_id.as_deref(),
                Some(generation.generation_id.as_str())
            );
            assert_ne!(generation.generation_id, initial.generation_id);
            assert_ne!(before, after);
            published += 1;
            rows.push(serde_json::json!({"job_id":job.job_id,"ack":"refused","reason":refusal.message,"terminal_generation":generation.generation_id,"terminal_receipt":terminal_status,"before":before,"after":after}));
        }
        assert_eq!(snapshot(&root.path().join("notes")), corpus);
        assert!(active(Arc::clone(&engine)).is_none());
    }
    assert!(cancelled > 0 && published > 0);
    println!(
        "T05_REMOTE_RACE_EVIDENCE {}",
        serde_json::json!({"cancelled":cancelled,"published":published,"cases":rows,"standing":"framed actual mutation/cancellation ordering, controlled processes only; installed/model proof insufficient"})
    );
}

#[test]
fn actual_framed_publication_started_refusal_resolves_completed_generation() {
    use crate::types::{CorpusKind, FileRecord};
    let root = tempfile::Builder::new()
        .prefix("remote-publication-")
        .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())
        .unwrap();
    let original = root.path().join("original.txt");
    fs::write(&original, b"preserve private original bytes").unwrap();
    service_state::unlock(root.path()).unwrap();
    // Bounded internal records make the real Store commit phase observable.
    // They are mechanics fixtures, not admitted original-source/semantic evidence.
    let files = (0..50000)
        .map(|i| FileRecord {
            path: format!("notes/private-{i}.md"),
            size_bytes: 0,
            modified_at_unix_ms: 0,
            content_hash: "0".repeat(64),
            chunk_ids: vec![],
            corpus: CorpusKind::Project,
        })
        .collect();
    let store = Store::new(root.path());
    let previous = store
        .commit(
            files,
            vec![],
            BTreeMap::new(),
            "private-publication-control".into(),
            64,
        )
        .unwrap();
    let mut config = Config::default();
    config.indexing.store = "json".into();
    let engine = Arc::new(Engine::open(root.path(), config).unwrap());
    let worker = Arc::clone(&engine);
    let mutation =
        thread::spawn(move || roundtrip(worker, RequestType::Reembed, &serde_json::json!({})));
    let deadline = Instant::now() + Duration::from_secs(3);
    let publishing = loop {
        if let Some(job) = active(Arc::clone(&engine)) {
            if job
                .reasons
                .iter()
                .any(|r| r.contains("publication started"))
            {
                break job;
            }
        }
        assert!(
            Instant::now() < deadline,
            "did not observe bounded actual publication"
        );
        thread::yield_now();
    };
    let refusal = error(
        roundtrip(
            Arc::clone(&engine),
            RequestType::CancelJob,
            &CancelJobRequest {
                job_id: publishing.job_id.clone(),
            },
        ),
        "invalid_input",
    );
    assert!(refusal.message.contains("publication already started"));
    let result = mutation.join().unwrap();
    assert_eq!(result.status, "ok");
    let generation: crate::store::GenerationManifest =
        protocol::decode_payload(&result.payload).unwrap();
    assert_ne!(generation.generation_id, previous.generation_id);
    let terminal = status_job(Arc::clone(&engine), &publishing.job_id);
    assert_eq!(terminal.state, JobState::Completed);
    assert_eq!(
        terminal.generation_id.as_deref(),
        Some(generation.generation_id.as_str())
    );
    assert_eq!(
        fs::read(original).unwrap(),
        b"preserve private original bytes"
    );
    println!(
        "T05_PUBLICATION_REFUSAL_EVIDENCE {}",
        serde_json::json!({"observed_running":publishing,"cancel_refusal":refusal,"terminal":terminal,"previous_generation":previous.generation_id,"actual_generation":generation.generation_id,"record_fixture_count":50000,"standing":"actual Store publication mechanics only; internal records do not certify corpus provenance/queryability"})
    );
}
