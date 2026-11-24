use lorengine::{
    config::{EmbeddingBackendKind, EmbeddingConfig},
    embedder::{self, Embedder, HashingEmbedder},
    types::ModelState,
};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
fn config(mode: &str) -> EmbeddingConfig {
    let tool = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("backend.py");
    EmbeddingConfig {
        backend: EmbeddingBackendKind::Command,
        dimensions: 32,
        model_id: "protocol-adversary-not-a-model".into(),
        command: vec![tool.display().to_string(), mode.into()],
        timeout_seconds: 1,
        max_output_bytes: 100000,
        ..Default::default()
    }
}
#[test]
fn bounded_valid_protocol_and_truthful_status() {
    let e = embedder::build(&config("valid")).unwrap();
    assert!(matches!(e.status().state, ModelState::Unverified));
    assert_eq!(e.identity(), "command:protocol-adversary-not-a-model");
    let vectors = e.embed_batch(&["sample".into(), "second".into()]).unwrap();
    assert_eq!(vectors.len(), 2);
    assert_eq!(vectors[0].len(), 32);
    assert!((vectors[0][0] - 0.6).abs() < 1e-6);
    assert!((vectors[0][1] - 0.8).abs() < 1e-6);
    assert!(e.embed_batch(&[]).unwrap().is_empty());
    let h = HashingEmbedder::new(384, "lorengine-hashing-v1".into());
    assert!(matches!(h.status().state, ModelState::Bootstrap));
    assert!(!h.status().reasons.is_empty());
}
#[test]
fn output_failures_never_produce_vectors() {
    for mode in [
        "overflow",
        "stderr",
        "malformed",
        "unknown-field",
        "wrong-dim",
        "wrong-count",
        "zero",
        "huge",
        "exit",
    ] {
        let start = Instant::now();
        let e = embedder::build(&config(mode)).unwrap();
        assert!(e.embed_batch(&["sample".into()]).is_err(), "{mode}");
        assert!(start.elapsed() < Duration::from_secs(3), "{mode}");
    }
}
#[test]
fn deadline_cancels_input_inference_and_descendant_pipe_holds() {
    for mode in ["hang", "blocked-input", "descendant"] {
        let start = Instant::now();
        let dir = tempfile::tempdir().unwrap();
        let pids = dir.path().join("invocation-pids.json");
        let mut c = config(mode);
        c.command.push(pids.display().to_string());
        let e = embedder::build(&c).unwrap();
        let error = e.embed_batch(&["x".repeat(90000)]).unwrap_err().to_string();
        assert!(error.contains("deadline"), "{mode}: {error}");
        assert!(start.elapsed() < Duration::from_secs(3), "{mode}");
        let ids: Vec<u32> = serde_json::from_slice(&std::fs::read(&pids).unwrap()).unwrap();
        for pid in ids {
            let settling = Instant::now();
            loop {
                let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"));
                let exited = match stat {
                    Err(_) => true,
                    Ok(stat) => matches!(
                        stat.rsplit_once(") ").unwrap().1.chars().next().unwrap(),
                        'Z' | 'X'
                    ),
                };
                if exited {
                    break;
                }
                assert!(
                    settling.elapsed() < Duration::from_millis(200),
                    "{mode}: process {pid} still running after cleanup settling deadline"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
            println!("CLEANUP: {mode} process {pid} absent or exited after bounded cancellation");
        }
    }
}
#[test]
fn provenance_and_recipe_control_generation_identity() {
    let dir = tempfile::tempdir().unwrap();
    let model = dir.path().join("fixture-not-model");
    std::fs::write(&model, b"private protocol artifact").unwrap();
    let mut c = config("valid");
    c.model_path = Some(model.clone());
    c.model_blake3 = Some("0".repeat(64));
    assert!(embedder::build(&c).is_err());
    c.model_blake3 = Some(
        blake3::hash(b"private protocol artifact")
            .to_hex()
            .to_string(),
    );
    c.command_blake3 = Some("0".repeat(64));
    assert!(embedder::build(&c).is_err());
    c.command_blake3 = Some(
        blake3::hash(&std::fs::read(&c.command[0]).unwrap())
            .to_hex()
            .to_string(),
    );
    c.tokenizer_identity = Some("fixture-tokenizer-v1".into());
    c.preprocessing_identity = Some("fixture-recipe-v1".into());
    let e = embedder::build(&c).unwrap();
    let identity = e.identity();
    assert!(matches!(e.status().state, ModelState::Unverified));
    c.preprocessing_identity = Some("fixture-recipe-v2".into());
    assert_ne!(embedder::build(&c).unwrap().identity(), identity);
    std::fs::write(&model, b"changed").unwrap();
    assert!(e.embed_batch(&["sample".into()]).is_err());
    assert!(matches!(e.status().state, ModelState::Blocked));
}
#[test]
fn bounds_are_enforced_at_public_construction_and_input() {
    let mut c = config("valid");
    c.dimensions = 0;
    assert!(embedder::build(&c).is_err());
    c = config("valid");
    c.max_output_bytes = 0;
    assert!(embedder::build(&c).is_err());
    c = config("valid");
    c.timeout_seconds = 0;
    assert!(embedder::build(&c).is_err());
    c = config("valid");
    c.command_blake3 = Some("invalid".into());
    assert!(embedder::build(&c).is_err());
    c = config("valid");
    c.batch_size = 1;
    let e = embedder::build(&c).unwrap();
    assert!(e.embed_batch(&["a".into(), "b".into()]).is_err());
    assert!(e.embed_batch(&["x".repeat(100001)]).is_err());
}

// Diagnostic of a frozen producer gap, not an acceptance assertion.
#[test]
#[ignore = "historical frozen-v1 producer-gap diagnostic; integrated T04/T07 owns compatibility acceptance"]
fn diagnostic_frozen_engine_does_not_refuse_mismatched_generation_identity() {
    use lorengine::{config::Config, engine::Engine, service_state, types::QueryOptions};
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("notes")).unwrap();
    std::fs::write(
        root.path().join("notes/sample.md"),
        "# Private sample\nThe terminal remembers current deployment intent.\n",
    )
    .unwrap();
    service_state::unlock(root.path()).unwrap();
    let mut cfg = Config::default();
    cfg.embedding = config("valid");
    cfg.embedding.preprocessing_identity = Some("fixture-recipe-v1".into());
    let engine = Engine::open(root.path(), cfg.clone()).unwrap();
    let generation = engine
        .index_path(&root.path().join("notes/sample.md"))
        .unwrap();
    drop(engine);
    cfg.embedding.preprocessing_identity = Some("fixture-recipe-v2".into());
    let selected = embedder::build(&cfg.embedding).unwrap().identity();
    assert_ne!(selected, generation.model_identity);
    let engine = Engine::open(root.path(), cfg).unwrap();
    let result = engine.query("deployment intent", QueryOptions::default());
    assert!(
        result.is_ok(),
        "producer behavior changed; re-audit and refreeze contract"
    );
    println!("DIAGNOSTIC: query accepted generation identity {} with selected {}. This is a compatibility blocker, not PASS.",generation.model_identity,selected);
}

#[test]
fn missing_model_adapter_and_postconstruction_tool_drift_fail_closed() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mut c = config("valid");
    c.model_path = Some(dir.path().join("absent-model"));
    assert!(embedder::build(&c)
        .err()
        .unwrap()
        .to_string()
        .contains("does not exist"));
    c = config("valid");
    c.command[0] = dir.path().join("absent-adapter").display().to_string();
    let absent = embedder::build(&c).unwrap();
    assert!(matches!(absent.status().state, ModelState::Unverified));
    assert!(absent
        .status()
        .reasons
        .iter()
        .any(|r| r.contains("unavailable")));
    assert!(absent.embed_batch(&["sample".into()]).is_err());
    c.command_blake3 = Some("0".repeat(64));
    assert!(embedder::build(&c).is_err());
    c = config("valid");
    c.model_blake3 = Some("0".repeat(64));
    assert!(embedder::build(&c).is_err());
    c = config("valid");
    let tool = dir.path().join("private-adapter.py");
    std::fs::copy(&c.command[0], &tool).unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
    c.command[0] = tool.display().to_string();
    c.command_blake3 = Some(
        blake3::hash(&std::fs::read(&tool).unwrap())
            .to_hex()
            .to_string(),
    );
    let e = embedder::build(&c).unwrap();
    std::fs::write(
        &tool,
        b"#!/usr/bin/python3\nraise Exception('must never execute')\n",
    )
    .unwrap();
    assert!(matches!(e.status().state, ModelState::Blocked));
    assert!(e
        .embed_batch(&["sample".into()])
        .unwrap_err()
        .to_string()
        .contains("digest mismatch"));
}

#[test]
fn command_normalizes_tiny_and_subnormal_outputs_to_unit_length() {
    for (mode, expected) in [
        ("tiny", 1.0_f64 / 5.0_f64.sqrt()),
        ("subnormal", 1.0_f64 / 2.0_f64.sqrt()),
    ] {
        let e = embedder::build(&config(mode)).unwrap();
        let vectors = e
            .embed_batch(&["private tiny-vector sample".into()])
            .unwrap();
        let vector = &vectors[0];
        let norm = vector
            .iter()
            .map(|v| f64::from(*v).powi(2))
            .sum::<f64>()
            .sqrt();
        println!(
            "NORMALIZATION: {mode}, first={}, second={}, norm={norm}",
            vector[0], vector[1]
        );
        assert!(
            (norm - 1.0).abs() < 1e-6,
            "{mode}: output not unit length: {norm}"
        );
        assert!(
            (f64::from(vector[0]) - expected).abs() < 1e-6,
            "{mode}: direction changed"
        );
        assert!(vector[1] < 0.0);
        assert!(vector[2..].iter().all(|v| *v == 0.0));
    }
}

#[test]
fn public_normalize_handles_finite_f32_range_and_preserves_zero() {
    for value in [f32::from_bits(1), 1e-30_f32, 3.0, f32::MAX] {
        let mut vector = [value, -value, 0.0];
        embedder::normalize(&mut vector);
        let norm = vector
            .iter()
            .map(|v| f64::from(*v).powi(2))
            .sum::<f64>()
            .sqrt();
        assert!(
            (norm - 1.0).abs() < 1e-6,
            "input {value}: output norm {norm}"
        );
        assert!((vector[0] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        assert_eq!(vector[0], -vector[1]);
        assert_eq!(vector[2], 0.0);
    }
    let mut zero = [0.0_f32; 32];
    embedder::normalize(&mut zero);
    assert_eq!(zero, [0.0; 32]);
}
