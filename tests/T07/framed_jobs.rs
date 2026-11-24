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
#[test]
fn remote_job_observation_cancel_ack_and_terminal_are_distinct() {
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
    let idle = roundtrip(
        Arc::clone(&engine),
        RequestType::ActiveJob,
        &protocol::ActiveJobRequest::default(),
    );
    assert_eq!(idle.status, "ok");
    assert!(
        protocol::decode_payload::<Option<JobReceipt>>(&idle.payload)
            .unwrap()
            .is_none()
    );
    error(
        roundtrip(
            Arc::clone(&engine),
            RequestType::ActiveJob,
            &serde_json::json!({"job_id":"invented"}),
        ),
        "protocol_error",
    );
    let working = Arc::clone(&engine);
    let operation =
        thread::spawn(move || roundtrip(working, RequestType::Reembed, &serde_json::json!({})));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !signal.join("entered.json").exists() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    let observed = roundtrip(
        Arc::clone(&engine),
        RequestType::ActiveJob,
        &protocol::ActiveJobRequest::default(),
    );
    assert_eq!(observed.status, "ok");
    let observation = protocol::decode_payload::<Option<JobReceipt>>(&observed.payload)
        .unwrap()
        .unwrap();
    assert!(uuid::Uuid::parse_str(&observation.job_id).is_ok());
    assert_eq!(snapshot(&root.path().join(".lorengine/index")), before);
    assert_eq!(snapshot(&root.path().join("notes")), corpus_before);
    assert_eq!(observation.operation, "reembed");
    assert_eq!(observation.state, JobState::Running);
    let status = roundtrip(
        Arc::clone(&engine),
        RequestType::Status,
        &serde_json::json!({}),
    );
    assert_eq!(status.status, "ok");
    let status: StatusInfo = protocol::decode_payload(&status.payload).unwrap();
    assert_eq!(status.active_job.as_deref(), Some("reembed"));
    // StatusInfo remains the operation label; active_job supplies unique identity.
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
    let terminal = error(operation.join().unwrap(), "job_cancelled");
    assert!(terminal.message.contains(&observation.job_id));
    let finished = roundtrip(
        Arc::clone(&engine),
        RequestType::ActiveJob,
        &protocol::ActiveJobRequest::default(),
    );
    assert!(
        protocol::decode_payload::<Option<JobReceipt>>(&finished.payload)
            .unwrap()
            .is_none()
    );
    let cancelled = roundtrip(
        Arc::clone(&engine),
        RequestType::JobStatus,
        &protocol::JobStatusRequest {
            job_id: observation.job_id.clone(),
        },
    );
    let cancelled: JobReceipt = protocol::decode_payload(&cancelled.payload).unwrap();
    assert_eq!(cancelled.state, JobState::Cancelled);
    assert!(cancelled.generation_id.is_none());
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
            RequestType::JobStatus,
            &serde_json::json!({}),
        ),
        "protocol_error",
    );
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
            RequestType::ActiveJob,
            &protocol::ActiveJobRequest::default(),
        ),
        "locked_off",
    );
    assert_eq!(snapshot(&root.path().join(".lorengine/index")), before);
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
            RequestType::JobStatus,
            &protocol::JobStatusRequest {
                job_id: observation.job_id.clone(),
            },
        ),
        "locked_off",
    );
    service_state::unlock(root.path()).unwrap();
    fs::remove_file(signal.join("release")).unwrap();
    fs::remove_file(signal.join("entered.json")).unwrap();
    let working = Arc::clone(&engine);
    let completion =
        thread::spawn(move || roundtrip(working, RequestType::Reembed, &serde_json::json!({})));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !signal.join("entered.json").exists() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    let running = roundtrip(
        Arc::clone(&engine),
        RequestType::ActiveJob,
        &protocol::ActiveJobRequest::default(),
    );
    let running = protocol::decode_payload::<Option<JobReceipt>>(&running.payload)
        .unwrap()
        .unwrap();
    assert_ne!(running.job_id, observation.job_id);
    fs::write(signal.join("release"), b"completion allowed").unwrap();
    let completed_response = completion.join().unwrap();
    assert_eq!(completed_response.status, "ok");
    let manifest: crate::store::GenerationManifest =
        protocol::decode_payload(&completed_response.payload).unwrap();
    let completed = roundtrip(
        Arc::clone(&engine),
        RequestType::JobStatus,
        &protocol::JobStatusRequest {
            job_id: running.job_id.clone(),
        },
    );
    let completed: JobReceipt = protocol::decode_payload(&completed.payload).unwrap();
    assert_eq!(completed.state, JobState::Completed);
    assert_eq!(
        completed.generation_id.as_deref(),
        Some(manifest.generation_id.as_str())
    );
    error(
        roundtrip(
            Arc::clone(&engine),
            RequestType::CancelJob,
            &CancelJobRequest {
                job_id: running.job_id,
            },
        ),
        "invalid_input",
    );
    error(
        roundtrip(
            Arc::clone(&engine),
            RequestType::JobStatus,
            &protocol::JobStatusRequest {
                job_id: observation.job_id.clone(),
            },
        ),
        "invalid_input",
    );
    assert_eq!(snapshot(&root.path().join("notes")), corpus_before);
    let index_completed = snapshot(&root.path().join(".lorengine/index"));
    fs::remove_file(signal.join("release")).unwrap();
    fs::remove_file(signal.join("entered.json")).unwrap();
    fs::write(signal.join("fail"), b"bounded controlled failure").unwrap();
    let working = Arc::clone(&engine);
    let failure =
        thread::spawn(move || roundtrip(working, RequestType::Reembed, &serde_json::json!({})));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !signal.join("entered.json").exists() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    let running = roundtrip(
        Arc::clone(&engine),
        RequestType::ActiveJob,
        &protocol::ActiveJobRequest::default(),
    );
    let running = protocol::decode_payload::<Option<JobReceipt>>(&running.payload)
        .unwrap()
        .unwrap();
    fs::write(signal.join("release"), b"explicit failure release").unwrap();
    error(failure.join().unwrap(), "embedding_failed");
    let interrupted = roundtrip(
        Arc::clone(&engine),
        RequestType::JobStatus,
        &protocol::JobStatusRequest {
            job_id: running.job_id,
        },
    );
    let interrupted: JobReceipt = protocol::decode_payload(&interrupted.payload).unwrap();
    assert_eq!(interrupted.state, JobState::Interrupted);
    assert_eq!(
        snapshot(&root.path().join(".lorengine/index")),
        index_completed
    );
    println!(
        "T01_INTERRUPTED_RECEIPT {}",
        serde_json::to_string(&interrupted).unwrap()
    );
    println!(
        "T01_TERMINAL_RECEIPTS {}",
        serde_json::json!({"cancelled":cancelled,"completed":completed,"capacity":1,"evicted_cancelled_id_refused":true})
    );
    println!(
        "T01_JOB_OBSERVATION_V4_EVIDENCE {}",
        serde_json::json!({"initial_generation":initial.generation_id,"job_observation":observation,"status_active_job":status.active_job,"cancel_ack":ack,"terminal_error_class":terminal.class,"before_index_blake3":before,"after_index_blake3":after,"corpus_blake3":corpus_before,"backend_calls":1,"route":"UnixStream::pair actual serve_client framed MessagePack, no listening service","remote_unique_job_route":"active_job -> Option<JobReceipt>; actual framed serve_client"})
    );
}
