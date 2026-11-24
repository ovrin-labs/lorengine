//! T02W5: real-model acceptance for the pinned Qwen3-Embedding-0.6B llama.cpp adapter.
//! These tests start the adapter's ephemeral loopback llama-server. They require the pinned model
//! (/example/operator/80_stratum/models/embeddings); set LORENGINE_T02_SKIP_REAL_MODEL=1 to skip explicitly.
use lorengine::{
    config::{EmbeddingBackendKind, EmbeddingConfig},
    embedder::{self, EmbedRole, Embedder},
    types::ModelState,
};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const NAME: &str = "qwen3-embedding-0.6b-q8_0";

fn skip() -> bool {
    std::env::var("LORENGINE_T02_SKIP_REAL_MODEL").is_ok_and(|v| v == "1")
}
fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/embedding").canonicalize().unwrap()
}
fn sha256(path: &Path) -> String {
    let out = Command::new("sha256sum").arg(path).output().unwrap();
    String::from_utf8(out.stdout).unwrap().split_whitespace().next().unwrap().to_owned()
}
fn b3(path: &Path) -> String {
    blake3::Hasher::new().update_reader(fs::File::open(path).unwrap()).unwrap().finalize().to_hex().to_string()
}
fn profile() -> Value {
    serde_json::from_slice(&fs::read(dir().join(format!("profiles/{NAME}.json"))).unwrap()).unwrap()
}
fn model() -> PathBuf {
    let p = PathBuf::from(profile()["default_model_path"].as_str().unwrap());
    assert!(p.is_file(), "pinned model missing: {} (set LORENGINE_T02_SKIP_REAL_MODEL=1 to skip)", p.display());
    p
}
fn adapter_args(device: &str) -> Vec<String> {
    let d = dir();
    let prof = d.join(format!("profiles/{NAME}.json"));
    let ad = d.join("lorengine_embed_llama.py");
    vec![
        ad.display().to_string(),
        "--profile".into(), prof.display().to_string(),
        "--profile-sha256".into(), sha256(&prof),
        "--adapter-sha256".into(), sha256(&ad),
        "--device".into(), device.into(),
        "--threads".into(), "4".into(),
    ]
}
fn run_adapter(extra: &[&str], device: &str, stdin: Option<&str>) -> (i32, String, String) {
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.args(adapter_args(device)).args(extra).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    {
        use std::io::Write;
        let mut i = child.stdin.take().unwrap();
        if let Some(s) = stdin {
            i.write_all(s.as_bytes()).unwrap();
        }
    }
    let o = child.wait_with_output().unwrap();
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into(), String::from_utf8_lossy(&o.stderr).into())
}
fn config(device: &str, model_path: &Path, pin_model: bool) -> EmbeddingConfig {
    let p = profile();
    let mut command = vec!["/usr/bin/python3".to_owned()];
    command.extend(adapter_args(device));
    EmbeddingConfig {
        backend: EmbeddingBackendKind::Command,
        dimensions: 1024,
        model_id: p["model_id"].as_str().unwrap().into(),
        command,
        command_blake3: Some(b3(&fs::canonicalize("/usr/bin/python3").unwrap())),
        model_path: Some(model_path.to_path_buf()),
        model_blake3: pin_model.then(|| b3(model_path)),
        tokenizer_identity: Some(format!("qwen3-bpe-gguf;eos=151643;probes-sha256={}", p["tokenizer"]["probes_sha256"].as_str().unwrap())),
        preprocessing_identity: Some(format!("lorengine-embed-llama/1;generation={};query=q1", p["generation_id"].as_str().unwrap())),
        batch_size: 64,
        timeout_seconds: 180,
        max_output_bytes: 16_777_216,
        ..Default::default()
    }
}
fn cos(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

#[test]
fn golden_self_test_passes_on_gpu_and_cpu_only() {
    if skip() { return; }
    model();
    for device in ["gpu", "cpu"] {
        let (code, out, err) = run_adapter(&["--self-test"], device, None);
        assert_eq!(code, 0, "{device}: {err}");
        let v: Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(v["state"], "ready");
        assert_eq!(v["golden_texts"], 30);
        let worst = v["golden_worst_cosine"].as_f64().unwrap();
        assert!(worst >= 0.999, "{device} golden cosine {worst}");
        eprintln!("GOLDEN {device}: worst cosine {worst}");
    }
}

#[test]
fn pinned_command_embedder_end_to_end_with_query_profile() {
    if skip() { return; }
    let m = model();
    let e = embedder::build(&config("gpu", &m, true)).unwrap();
    assert!(e.identity().starts_with("command:qwen3-embedding-0.6b-q8_0:"));
    assert_eq!(e.dimensions(), 1024);
    let st = e.status();
    assert_eq!(st.backend, "command");
    assert!(!matches!(st.state, ModelState::Blocked));
    let docs: Vec<String> = [
        "LOR-045 pins the actual local embedding model artifact, hash, tokenizer and pooling.",
        "The quick brown fox jumps over the lazy dog.",
    ].iter().map(|s| s.to_string()).collect();
    let dv = e.embed_batch(&docs).unwrap();
    assert_eq!(dv.len(), 2);
    for v in &dv {
        assert_eq!(v.len(), 1024);
        assert!((cos(v, v) - 1.0).abs() < 1e-4);
    }
    let q = vec!["Which requirement says to pin the embedding model hash?".to_owned()];
    let qv = e.embed_batch_role(&q, EmbedRole::Query).unwrap();
    assert!(cos(&qv[0], &dv[0]) > cos(&qv[0], &dv[1]) + 0.15, "semantic ordering");
    // the query profile is applied: same text as a document embeds differently
    let as_doc = e.embed_batch(&q).unwrap();
    assert!(cos(&qv[0], &as_doc[0]) < 0.999);
}

#[test]
fn wrong_model_hash_is_refused() {
    if skip() { return; }
    let m = model();
    // 1. Lorengine-level pin: wrong model_blake3 refuses at build.
    let mut bad = config("gpu", &m, true);
    bad.model_blake3 = Some("0".repeat(64));
    assert!(embedder::build(&bad).err().expect("must refuse").to_string().contains("digest mismatch"));
    // 2. Adapter-level pin: a tampered copy (one appended byte) is refused before any server starts.
    let tmp = tempfile::tempdir().unwrap();
    let tampered = tmp.path().join("tampered.gguf");
    fs::copy(&m, &tampered).unwrap();
    {
        use std::io::Write;
        fs::OpenOptions::new().append(true).open(&tampered).unwrap().write_all(&[0]).unwrap();
    }
    let started = std::time::Instant::now();
    let (code, out, err) = run_adapter(&["--model-path", tampered.to_str().unwrap()], "gpu",
        Some(&format!(r#"{{"model_id":"x","model_path":"{}","dimensions":1024,"texts":["a"]}}"#, tampered.display())));
    assert_eq!(code, 3, "{err}");
    assert!(out.is_empty(), "stdout must stay empty on refusal");
    let line: Value = serde_json::from_str(err.trim().lines().last().unwrap()).unwrap();
    assert_eq!(line["lorengine_embedder_state"], "degraded");
    assert_eq!(line["code"], "model_hash_mismatch");
    assert!(started.elapsed().as_secs() < 30);
    // 3. Through Lorengine with only the adapter pin: the structured refusal surfaces as an embedding error.
    let e = embedder::build(&config("gpu", &tampered, false)).unwrap();
    let err = e.embed_batch(&["a".to_owned()]).unwrap_err().to_string();
    assert!(err.contains("model_hash_mismatch"), "{err}");
}

#[test]
fn golden_mismatch_and_unpinned_artifacts_refuse_with_structured_state() {
    if skip() { return; }
    model();
    let tmp = tempfile::tempdir().unwrap();
    // changed query instruction -> query goldens diverge -> golden_mismatch
    let mut p = profile();
    p["query_template"] = Value::String("Query: {text}".into());
    let altered = tmp.path().join("altered.json");
    fs::write(&altered, serde_json::to_vec(&p).unwrap()).unwrap();
    let d = dir();
    let out = Command::new("/usr/bin/python3")
        .arg(d.join("lorengine_embed_llama.py"))
        .args(["--profile", altered.to_str().unwrap(), "--dev-unpinned", "--self-test", "--device", "gpu"])
        .output().unwrap();
    assert_eq!(out.status.code(), Some(3));
    let line: Value = serde_json::from_str(String::from_utf8_lossy(&out.stderr).trim().lines().last().unwrap()).unwrap();
    assert_eq!(line["code"], "golden_mismatch", "{line}");
    // wrong argv pins
    let (c1, _, e1) = run_adapter_with_override("--profile-sha256", &"1".repeat(64));
    assert_eq!(c1, 3);
    assert!(e1.contains("profile_hash_mismatch"), "{e1}");
    let (c2, _, e2) = run_adapter_with_override("--adapter-sha256", &"2".repeat(64));
    assert_eq!(c2, 3);
    assert!(e2.contains("adapter_hash_mismatch"), "{e2}");
}

fn run_adapter_with_override(flag: &str, value: &str) -> (i32, String, String) {
    let mut args = adapter_args("gpu");
    let i = args.iter().position(|a| a == flag).unwrap();
    args[i + 1] = value.into();
    let o = Command::new("/usr/bin/python3").args(args).arg("--self-test").output().unwrap();
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into(), String::from_utf8_lossy(&o.stderr).into())
}
