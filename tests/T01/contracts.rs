use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use lorengine::client::{self, DaemonObservation};
use lorengine::config::Config;
use lorengine::engine::Engine;
use lorengine::protocol::{self, QueryRequest, RequestEnvelope, RequestType};
use lorengine::service_state;
use lorengine::store::Store;
use lorengine::types::*;
use tempfile::TempDir;

fn private_temp() -> TempDir {
    tempfile::Builder::new()
        .prefix("t01-check-")
        .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())
        .unwrap()
}

fn snapshot(root: &Path) -> BTreeMap<String, String> {
    fn visit(root: &Path, p: &Path, output: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(p).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                visit(root, &p, output);
            } else {
                output.insert(
                    p.strip_prefix(root).unwrap().display().to_string(),
                    blake3::hash(&fs::read(&p).unwrap()).to_hex().to_string(),
                );
            }
        }
    }
    let mut output = BTreeMap::new();
    visit(root, root, &mut output);
    output
}
fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let p = entry.path();
        let to = dst.join(entry.file_name());
        if p.is_dir() {
            copy_tree(&p, &to);
        } else {
            fs::copy(p, to).unwrap();
        }
    }
}
fn old_project() -> TempDir {
    let root = private_temp();
    copy_tree(
        Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/T01/fixtures/legacy-index"
        )),
        &root.path().join(".lorengine/index"),
    );
    service_state::unlock(root.path()).unwrap();
    root
}
fn old_config() -> Config {
    {
        let mut config = Config::from_toml(include_str!("fixtures/legacy-config.toml")).unwrap();
        config.indexing.store = "json".into();
        config
    }
}
#[test]
fn actual_baseline_generation_and_context_remain_readable_without_migration() {
    let root = old_project();
    let before = snapshot(root.path());
    let store = Store::new(root.path());
    let old = store.load_current().unwrap().unwrap();
    assert_eq!(old.manifest.format_version, 1);
    assert!(old.chunks.iter().all(|c| c.source_reference.is_none()));
    let engine = Engine::open(root.path(), old_config()).unwrap();
    let pack = engine
        .query("Source corpus", QueryOptions::default())
        .unwrap();
    let receipt = pack.receipt.unwrap();
    assert_eq!(receipt.generation_id, old.manifest.generation_id);
    assert_eq!(receipt.source_digest, old.manifest.source_digest);
    assert_eq!(receipt.model_status.state, ModelState::Bootstrap);
    assert_eq!(
        receipt.query_blake3,
        blake3::hash(b"Source corpus").to_hex().to_string()
    );
    assert!(receipt
        .warnings
        .iter()
        .any(|w| w.contains("no verified native")));
    assert!(engine.status().unwrap().queryable);
    assert_eq!(snapshot(root.path()), before);
    let old_pack: ContextPack =
        serde_json::from_str(include_str!("fixtures/legacy-context.json")).unwrap();
    assert!(old_pack.receipt.is_none());
    assert!(serde_json::to_value(&old_pack)
        .unwrap()
        .get("receipt")
        .is_none());
}
fn reference() -> SourceReference {
    SourceReference {
        schema_version: 1,
        source_id: "voice:meeting:chunk-12".into(),
        source_kind: SourceKind::Voxtype,
        admitted_path: "notes/08_35_transcript.json".into(),
        admitted_blake3: blake3::hash(include_bytes!(
            "fixtures/acceptance/notes/08_35_transcript.json"
        ))
        .to_hex()
        .to_string(),
        original_path: Some(
            "/example/operator/.local/share/voxtype/meetings/2026-10-01-2026-10-01-08_35/transcript.json"
                .into(),
        ),
        original_blake3: None,
        locator: SourceLocator {
            segment_id: Some(12),
            start_ms: Some(180000),
            end_ms: Some(210000),
            ..Default::default()
        },
        standing: SourceStanding::Derived,
        authority: AuthorityStanding::Operator,
        supersedes: Vec::new(),
        annotations: BTreeMap::new(),
    }
}
#[test]
fn reference_survives_store_and_context_while_unsupported_versions_are_refused() {
    let root = old_project();
    let store = Store::new(root.path());
    let mut g = store.load_current().unwrap().unwrap();
    for c in &mut g.chunks {
        c.source_reference = Some(reference());
    }
    store
        .commit(
            g.files,
            g.chunks,
            g.embeddings,
            g.manifest.model_identity,
            g.manifest.embedding_dimensions,
        )
        .unwrap();
    let engine = Engine::open(root.path(), old_config()).unwrap();
    let pack = engine
        .query("Source corpus", QueryOptions::default())
        .unwrap();
    assert!(!pack.primary_anchors.is_empty());
    assert_eq!(
        pack.primary_anchors[0].source_reference.as_ref().unwrap(),
        &reference()
    );
    let mut r = reference();
    r.schema_version = 2;
    assert_eq!(r.validate().unwrap_err().public_class(), "invalid_input");
    let mut g = store.load_current().unwrap().unwrap();
    g.chunks[0].source_reference = Some(r);
    assert_eq!(
        store
            .commit(
                g.files,
                g.chunks,
                g.embeddings,
                g.manifest.model_identity,
                g.manifest.embedding_dimensions
            )
            .unwrap_err()
            .public_class(),
        "storage_error"
    );
    let mut r = reference();
    r.locator.end_ms = Some(179999);
    assert!(r.validate().is_err());
}
#[test]
fn opening_observation_preserves_absent_off_and_socket_residue() {
    let root = private_temp();
    service_state::unlock(root.path()).unwrap();
    let before = snapshot(root.path());
    let observation = client::inspect(root.path(), &Config::default()).unwrap();
    assert_eq!(observation.daemon, DaemonObservation::Absent);
    assert!(!observation.corpus.queryable);
    assert_eq!(observation.freshness, "unknown");
    assert_eq!(snapshot(root.path()), before);
    service_state::lock(root.path(), "intentional test off").unwrap();
    let before = snapshot(root.path());
    assert_eq!(
        client::inspect(root.path(), &Config::default())
            .unwrap()
            .daemon,
        DaemonObservation::IntentionallyOff
    );
    assert_eq!(snapshot(root.path()), before);
    service_state::unlock(root.path()).unwrap();
    fs::write(
        root.path().join(".lorengine/lorengd.sock"),
        "preserve residue",
    )
    .unwrap();
    let before = snapshot(root.path());
    assert_eq!(
        client::inspect(root.path(), &Config::default())
            .unwrap_err()
            .public_class(),
        "protocol_error"
    );
    assert_eq!(snapshot(root.path()), before);
}
#[test]
fn command_health_does_not_execute_backend_and_old_config_gets_bounds() {
    let root = private_temp();
    let mut config = old_config();
    assert_eq!(config.embedding.timeout_seconds, 30);
    assert_eq!(config.embedding.max_output_bytes, 16 * 1024 * 1024);
    config.embedding.backend = lorengine::config::EmbeddingBackendKind::Command;
    config.embedding.command = vec!["/unavailable/T01-command-must-never-start".into()];
    let engine = Engine::open(root.path(), config).unwrap();
    assert_eq!(
        engine.health().unwrap().model_status.unwrap().state,
        ModelState::Unverified
    );
    assert!(!root.path().join(".lorengine").exists());
    let mut config = old_config();
    config.embedding.timeout_seconds = 0;
    assert!(config.validate().is_err());
    assert!(
        !Config::from_toml(include_str!("../../lorengine.toml.example"))
            .unwrap()
            .indexing
            .auto_index
    );
}
#[test]
fn inherited_messagepack_payload_and_frame_limits_remain_compatible() {
    let old = serde_json::json!({"query":"intent"});
    let bytes = rmp_serde::to_vec_named(&old).unwrap();
    let request: QueryRequest = protocol::decode_payload(&bytes).unwrap();
    assert_eq!(request.options, QueryOptions::default());
    let envelope = protocol::request(RequestType::Query, &request).unwrap();
    let mut frame = Vec::new();
    protocol::write_frame(&mut frame, &envelope, 4096).unwrap();
    let decoded: RequestEnvelope =
        protocol::read_frame(&mut std::io::Cursor::new(&frame), 4096).unwrap();
    assert_eq!(decoded.request_type, RequestType::Query);
    assert!(
        protocol::read_frame::<_, RequestEnvelope>(&mut std::io::Cursor::new(&frame), 1).is_err()
    );
    assert!(protocol::read_frame::<_, RequestEnvelope>(
        &mut std::io::Cursor::new(&frame[..frame.len() - 1]),
        4096
    )
    .is_err());
}

/// This probe recognizes only named, typed capability outcomes, never arbitrary errors.
#[test]
fn lifecycle_capability_profiles_preserve_preview_and_refusal_semantics() {
    use lorengine::protocol::{ErrorResponse, ResponseEnvelope};
    use lorengine::types::GenerationPrunePlan;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    enum PruneProfile {
        ReservedV1,
        ImplementedV1(GenerationPrunePlan),
    }
    fn response<T: serde::Serialize>(
        socket: &Path,
        kind: RequestType,
        payload: &T,
    ) -> ResponseEnvelope {
        let mut stream = lorengine::transport::connect(socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        protocol::write_frame(
            &mut stream,
            &protocol::request(kind, payload).unwrap(),
            16 * 1024 * 1024,
        )
        .unwrap();
        protocol::read_frame(&mut stream, 16 * 1024 * 1024).unwrap()
    }
    fn refused(response: ResponseEnvelope, class: &str) -> ErrorResponse {
        assert_eq!(response.status, "error");
        let error: ErrorResponse = protocol::decode_payload(&response.payload).unwrap();
        assert_eq!(error.class, class);
        error
    }
    let root = private_temp();
    service_state::unlock(root.path()).unwrap();
    let config = root.path().join(".lorengine.toml");
    fs::create_dir(root.path().join("notes")).unwrap();
    fs::write(
        root.path().join("notes/provenance.md"),
        "# Preserved source\nPreview cannot mutate originals.\n",
    )
    .unwrap();
    fs::write(
        &config,
        "[indexing]\nstore=\"json\"\nauto_index=false\n[corpus]\nroots=[\"notes\"]\n[embedding]\ndimensions=64\n",
    )
    .unwrap();
    let engine = Engine::open(
        root.path(),
        Config::from_toml(&fs::read_to_string(&config).unwrap()).unwrap(),
    )
    .unwrap();
    for _ in 0..10 {
        engine.sync().unwrap();
    } // More than default retention: preview has real candidates.
    let active = engine.generation_info().unwrap().unwrap().generation_id;
    drop(engine);
    let before = snapshot(&root.path().join(".lorengine/index"));
    let original = fs::read(root.path().join("notes/provenance.md")).unwrap();
    let lock = fs::read(root.path().join(".lorengine/service-state.json")).unwrap();
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_lorengd"))
        .args(["--project", root.path().to_str().unwrap()])
        .env("LORENGINE_CONFIG", &config)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    struct Cleanup<'a>(&'a mut std::process::Child);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let cleanup = Cleanup(&mut daemon);
    let socket = root.path().join(".lorengine/lorengd.sock");
    let deadline = Instant::now() + Duration::from_secs(3);
    while !socket.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(socket.exists());
    let preview = response(&socket, RequestType::PlanPrune, &serde_json::json!({}));
    let profile = match preview.status.as_str() {
        "error" => {
            refused(preview, "unsupported_capability");
            PruneProfile::ReservedV1
        }
        "ok" => {
            let plan: GenerationPrunePlan = protocol::decode_payload(&preview.payload).unwrap();
            assert_eq!(plan.schema_version, 1);
            assert!(!plan.plan_id.is_empty());
            assert_eq!(plan.active_generation_id.as_deref(), Some(active.as_str()));
            assert!(!plan.will_write);
            assert!(
                !plan.blocked,
                "bounded ten-generation fixture must preview successfully"
            );
            assert!(
                !plan.candidates.is_empty(),
                "fixture exceeds retention; preview must identify eligible generations"
            );
            assert!(!plan.candidates.contains(&active));
            assert_eq!(plan.candidate_digest.len(), 64);
            assert!(plan.candidate_digest.bytes().all(|b| b.is_ascii_hexdigit()));
            let ids = plan
                .candidates
                .iter()
                .collect::<std::collections::HashSet<_>>();
            assert_eq!(ids.len(), plan.candidates.len());
            for id in &plan.candidates {
                assert!(
                    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                );
                assert!(!plan.protected_generations.contains(id));
                assert!(root
                    .path()
                    .join(".lorengine/index/generations")
                    .join(id)
                    .join("manifest.json")
                    .is_file());
            }
            let mut pairs = plan
                .candidates
                .iter()
                .map(|id| {
                    let bytes = fs::read(
                        root.path()
                            .join(".lorengine/index/generations")
                            .join(id)
                            .join("manifest.json"),
                    )
                    .unwrap();
                    format!("{}\0{}", id, blake3::hash(&bytes).to_hex())
                })
                .collect::<Vec<_>>();
            pairs.sort();
            assert_eq!(
                plan.candidate_digest,
                blake3::hash(pairs.join("\n").as_bytes())
                    .to_hex()
                    .to_string(),
                "preview must bind exact current candidate manifests"
            );
            PruneProfile::ImplementedV1(plan)
        }
        status => panic!("unknown protocol status {status}"),
    };
    assert_eq!(
        snapshot(&root.path().join(".lorengine/index")),
        before,
        "preview must be observational"
    );
    match profile {
        PruneProfile::ReservedV1 => {
            refused(
                response(&socket, RequestType::ApplyPrune, &serde_json::json!({})),
                "unsupported_capability",
            );
        }
        PruneProfile::ImplementedV1(mut plan) => {
            refused(
                response(
                    &socket,
                    RequestType::ApplyPrune,
                    &serde_json::json!({"plan":{"schema_version":1}}),
                ),
                "protocol_error",
            );
            assert_eq!(snapshot(&root.path().join(".lorengine/index")), before);
            plan.plan_id = "T01-intentionally-unbound-plan".into();
            plan.active_generation_id = None;
            plan.candidate_digest = "0".repeat(64);
            refused(
                response(
                    &socket,
                    RequestType::ApplyPrune,
                    &lorengine::protocol::ApplyPruneRequest { plan },
                ),
                "invalid_input",
            );
        }
    }
    let cancel = response(
        &socket,
        RequestType::CancelJob,
        &lorengine::protocol::CancelJobRequest {
            job_id: "T01-unknown-job-must-not-cancel-anything".into(),
        },
    );
    assert_eq!(cancel.status, "error");
    let error: ErrorResponse = protocol::decode_payload(&cancel.payload).unwrap();
    match error.class.as_str() {
        "unsupported_capability" => {} // Precisely reserved cancellation handler.
        "invalid_input" => assert_eq!(
            error.message,
            lorengine::Error::InvalidInput("unknown or completed job ID".into()).to_string()
        ), // Precisely amended Engine hook.
        other => panic!(
            "unrecognized cancellation refusal {other}: {}",
            error.message
        ),
    }
    assert_eq!(
        snapshot(&root.path().join(".lorengine/index")),
        before,
        "refused apply/cancel cannot publish or delete"
    );
    assert_eq!(
        fs::read(root.path().join("notes/provenance.md")).unwrap(),
        original
    );
    assert_eq!(
        fs::read(root.path().join(".lorengine/service-state.json")).unwrap(),
        lock
    );
    let stopped = response(&socket, RequestType::Shutdown, &serde_json::json!({}));
    assert_eq!(stopped.status, "ok");
    drop(cleanup);
}

#[path = "retention_config_v3.rs"]
mod retention_config_v3;
