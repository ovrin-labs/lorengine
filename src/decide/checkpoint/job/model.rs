//! Explicit finite loopback inference. No label reader, server launcher or automatic retry.
use super::*;
use crate::query_stores::labels::Producer;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

mod rehearsal;
pub mod tokens;
pub const MODEL_VERSION: &str = "kev-4b-q8-7c2ebed9-b11869-batch-v3";
#[derive(Serialize)]
pub struct CallLog {
    pub call: usize,
    pub item_id: String,
    pub repeat: bool,
    pub latency_ms: u128,
    pub valid: bool,
    pub failure: Option<Failure>,
    pub input_tokens: Option<u64>,
    pub cpu_input_tokens: Option<u64>,
    pub http_status: Option<u16>,
    pub error_class: Option<String>,
    pub repeat_changed: bool,
}
#[derive(Serialize)]
pub struct ModelReceipt {
    pub schema: String,
    pub records: usize,
    pub predictions_sha256: String,
    pub bundle_sha256: String,
    pub rule_predictions_sha256: String,
    pub classes_sha256: String,
    pub model_version: String,
    pub executable_sha256: String,
    pub attempted_calls: usize,
    pub valid_calls: usize,
    pub stability_500_pass: bool,
    pub repeat_disagreements: usize,
    pub startup_ms: u128,
    pub warmup_ms: u128,
    pub warmup_valid: bool,
    pub warmup_http_status: Option<u16>,
    pub warmup_error_class: Option<String>,
    pub token_counts_sha256: String,
    pub cpu_rehearsal_sha256: String,
    pub synthetic_fixtures_sha256: String,
    pub per_call_seconds: u64,
    pub frozen_unix_seconds: u64,
    pub window: String,
}
struct Run {
    predictions: Vec<PredictionExport>,
    calls: Vec<CallLog>,
}
fn request(item: &FrozenItem) -> Result<Value> {
    let mut questions = serde_json::Map::new();
    for p in &item.packets {
        p.validate()?;
        let mut criteria = serde_json::Map::new();
        for c in &p.candidates {
            criteria.insert(c.id.clone(), Value::String(c.value.clone()));
        }
        if matches!(p.kind, LabelKind::Subject | LabelKind::Project) {
            criteria.insert(
                "__other".into(),
                Value::String("Another subject or project, outside these candidates".into()),
            );
            criteria.insert(
                "__unknown".into(),
                Value::String("Insufficient evidence to identify it".into()),
            );
        }
        let instructions=match p.kind {
            LabelKind::Subject=>"Choose the subject of this frozen session from the supplied literal candidates.",
            LabelKind::Project=>"Choose the known project this frozen session concerns.",
            LabelKind::Substantive=>"Does this frozen session contain substantive work or only chatter?",
            LabelKind::AdmissionRecommendation=>"Recommend embed for durable useful retrieval evidence, or skip for low-value bulk. This recommendation never changes corpus policy.",
        };
        questions.insert(
            kind_name(p.kind).into(),
            serde_json::json!({"type":"choice","instructions":instructions,"criteria":criteria}),
        );
    }
    Ok(serde_json::json!({"state":item.rendered,"questions":questions}))
}
fn decode(item: &FrozenItem, value: &Value) -> std::result::Result<Vec<PredictionExport>, Failure> {
    let answers = value["answers"].as_object().ok_or(Failure::Malformed)?;
    if answers.len() != item.packets.len() {
        return Err(Failure::Malformed);
    }
    let mut out = Vec::new();
    for p in &item.packets {
        let answer = &value["answers"][kind_name(p.kind)];
        if answer["type"].as_str() != Some("choice") {
            return Err(Failure::Malformed);
        }
        let chosen = answer["choice"].as_str().ok_or(Failure::Malformed)?;
        let selected = if p.candidates.iter().any(|c| c.id == chosen) {
            Selection::Candidate(chosen.into())
        } else if matches!(p.kind, LabelKind::Subject | LabelKind::Project) && chosen == "__other" {
            Selection::Other
        } else if matches!(p.kind, LabelKind::Subject | LabelKind::Project) && chosen == "__unknown"
        {
            Selection::Unknown
        } else {
            return Err(Failure::Malformed);
        };
        let confidence = answer["confidence"]
            .as_f64()
            .filter(|n| n.is_finite() && (0.0..=1.0).contains(n))
            .ok_or(Failure::Malformed)?;
        let probabilities = answer["probabilities"]
            .as_object()
            .ok_or(Failure::Malformed)?;
        let expected = p.candidates.len()
            + if matches!(p.kind, LabelKind::Subject | LabelKind::Project) {
                2
            } else {
                0
            };
        if probabilities.len() != expected || !probabilities.contains_key(chosen) {
            return Err(Failure::Malformed);
        }
        let mut sum = 0.0;
        for (id, probability) in probabilities {
            if !p.candidates.iter().any(|c| &c.id == id)
                && !(matches!(p.kind, LabelKind::Subject | LabelKind::Project)
                    && (id == "__other" || id == "__unknown"))
            {
                return Err(Failure::Malformed);
            }
            sum += probability
                .as_f64()
                .filter(|n| n.is_finite() && (0.0..=1.0).contains(n))
                .ok_or(Failure::Malformed)?;
        }
        if (sum - 1.0).abs() > 0.02 {
            return Err(Failure::Malformed);
        }
        let mut record = p
            .record(selected, Producer::Model(MODEL_VERSION.into()))
            .map_err(|_| Failure::Malformed)?;
        record.unvalidated_score = Some(confidence);
        out.push(export_prediction(p, &record).map_err(|_| Failure::Malformed)?);
    }
    Ok(out)
}
fn unavailable(item: &FrozenItem, failure: Failure) -> Result<Vec<PredictionExport>> {
    item.packets
        .iter()
        .map(|p| {
            let mut exported = export_prediction(
                p,
                &p.record(Selection::Abstain, Producer::Model(MODEL_VERSION.into()))?,
            )?;
            exported.failure = Some(failure);
            Ok(exported)
        })
        .collect()
}
fn run(
    bundle: &Bundle,
    max_calls: usize,
    deadline: Instant,
    per_call: Duration,
    mut transport: impl FnMut(&Value, Duration, &mut Diagnostics) -> std::result::Result<Value, Failure>,
) -> Result<Run> {
    if bundle.items.is_empty() {
        return Err(invalid());
    }
    let mut predictions: Vec<_> = bundle
        .items
        .iter()
        .map(|i| unavailable(i, Failure::Unavailable))
        .collect::<Result<_>>()?;
    let mut calls = Vec::new();
    for n in 0..max_calls {
        if Instant::now() >= deadline {
            break;
        }
        let index = n % bundle.items.len();
        let item = &bundle.items[index];
        let req = request(item)?;
        let start = Instant::now();
        let mut diagnostics = Diagnostics::default();
        let response = transport(
            &req,
            deadline.saturating_duration_since(start).min(per_call),
            &mut diagnostics,
        );
        let tokens = response
            .as_ref()
            .ok()
            .and_then(|v| v["usage"]["input_tokens"].as_u64());
        let result = response.and_then(|value| decode(item, &value));
        let failure = result.as_ref().err().copied();
        let changed = n >= bundle.items.len()
            && result.as_ref().ok().is_some_and(|p| {
                p.iter()
                    .zip(&predictions[index])
                    .any(|(a, b)| a.label.selected != b.label.selected)
            });
        if n < bundle.items.len() {
            predictions[index] = match result {
                Ok(p) => p,
                Err(f) => unavailable(item, f)?,
            };
        }
        calls.push(CallLog {
            call: n + 1,
            item_id: item.id.clone(),
            repeat: n >= bundle.items.len(),
            latency_ms: start.elapsed().as_millis(),
            valid: failure.is_none(),
            failure,
            input_tokens: tokens,
            cpu_input_tokens: None,
            http_status: diagnostics.http_status,
            error_class: diagnostics
                .error_class
                .or(match failure {
                    Some(Failure::Malformed) => Some("malformed_response"),
                    Some(Failure::Timeout) => Some("timeout"),
                    Some(Failure::Unavailable) => Some("server_unavailable"),
                    None => None,
                })
                .map(str::to_owned),
            repeat_changed: changed,
        });
        // A stall ends this attempt. No retry or server restart; remaining predictions abstain.
        if matches!(failure, Some(Failure::Timeout | Failure::Unavailable)) {
            break;
        }
    }
    Ok(Run {
        predictions: predictions.into_iter().flatten().collect(),
        calls,
    })
}
#[derive(Default)]
struct Diagnostics {
    http_status: Option<u16>,
    error_class: Option<&'static str>,
}
fn classify_http_error(value: &Value) -> &'static str {
    let message = value["error"]["message"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase();
    if message.contains("batch") && (message.contains("question") || message.contains("option")) {
        "decision_batch_too_small"
    } else if message.contains("context") {
        "context_exceeded"
    } else if message.contains("layout") {
        "decision_layout_invalid"
    } else if message.contains("decode") {
        "decode_failed"
    } else {
        match value["error"]["type"].as_str() {
            Some("invalid_request_error") => "invalid_request",
            Some("server_error") => "server_error",
            _ => "http_error",
        }
    }
}
fn warmup(
    deadline: Instant,
    req: &Value,
    mut transport: impl FnMut(&Value, Duration) -> std::result::Result<Value, Failure>,
) -> bool {
    if Instant::now() >= deadline {
        return false;
    }
    transport(req, deadline.saturating_duration_since(Instant::now())).is_ok_and(|v| {
        let Some(questions) = req["questions"].as_object() else {
            return false;
        };
        v["answers"].as_object().is_some_and(|answers| {
            answers.len() == questions.len()
                && questions.iter().all(|(key, q)| {
                    let a = &answers[key];
                    a["type"] == "choice"
                        && a["choice"]
                            .as_str()
                            .is_some_and(|choice| q["criteria"].get(choice).is_some())
                        && a["confidence"]
                            .as_f64()
                            .is_some_and(|x| x.is_finite() && (0.0..=1.0).contains(&x))
                })
        })
    })
}
/// Fixed URL, no curl config/proxy/redirects; private requests travel on stdin, never argv/logs.
fn curl(
    path: &str,
    body: Option<&Value>,
    timeout: Duration,
    mut diagnostics: Option<&mut Diagnostics>,
) -> std::result::Result<Value, Failure> {
    if !matches!(path, "/health" | "/v1/systemone") {
        return Err(Failure::Unavailable);
    }
    let mut cmd = Command::new("/usr/bin/curl");
    cmd.args([
        "-q",
        "--silent",
        "--noproxy",
        "*",
        "--proxy",
        "",
        "--proto",
        "=http",
        "--connect-timeout",
        "2",
        "--max-time",
    ])
    .arg(format!("{:.3}", timeout.as_secs_f64().max(0.001)))
    .args(["--write-out", "\n%{http_code}"])
    .arg(format!("http://127.0.0.1:47260{path}"))
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    let bytes = body
        .map(serde_json::to_vec)
        .transpose()
        .map_err(|_| Failure::Malformed)?;
    if bytes.is_some() {
        cmd.args([
            "--header",
            "Content-Type: application/json",
            "--data-binary",
            "@-",
        ])
        .stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.spawn().map_err(|_| Failure::Unavailable)?;
    if let Some(bytes) = bytes {
        if let Some(mut stdin) = child.stdin.take() {
            if stdin.write_all(&bytes).is_err() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::Unavailable);
            }
        }
    }
    let output = child.wait_with_output().map_err(|_| Failure::Unavailable)?;
    if output.status.code() == Some(28) {
        if let Some(d) = diagnostics.as_mut() {
            d.error_class = Some("timeout");
        }
        return Err(Failure::Timeout);
    }
    if !output.status.success() || output.stdout.len() > 1024 * 1024 {
        if let Some(d) = diagnostics.as_mut() {
            d.error_class = Some("transport_error");
        }
        return Err(Failure::Unavailable);
    }
    let split = output
        .stdout
        .iter()
        .rposition(|b| *b == b'\n')
        .ok_or(Failure::Malformed)?;
    if let Some(d) = diagnostics.as_mut() {
        d.http_status = std::str::from_utf8(&output.stdout[split + 1..])
            .ok()
            .and_then(|s| s.parse().ok());
    }
    if output.stdout[split + 1..] != *b"200" {
        if let Some(d) = diagnostics.as_mut() {
            d.error_class = Some(
                serde_json::from_slice::<Value>(&output.stdout[..split])
                    .ok()
                    .as_ref()
                    .map(classify_http_error)
                    .unwrap_or("http_error"),
            );
        }
        return Err(Failure::Unavailable);
    }
    serde_json::from_slice(&output.stdout[..split]).map_err(|_| Failure::Malformed)
}
pub struct ServerOwner {
    pub lease_pid: u32,
    pub server_pid: u32,
}
fn owned_server(owner: &ServerOwner) -> bool {
    fs::read_to_string(format!("/proc/{}/status", owner.server_pid)).is_ok_and(|s| {
        let parent = s
            .lines()
            .find(|l| l.starts_with("PPid:"))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|n| n.parse::<u32>().ok());
        parent == Some(owner.lease_pid)
            && !s
                .lines()
                .any(|l| l.starts_with("State:") && l.split_whitespace().nth(1) == Some("Z"))
    })
}
/// Only an explicitly leased, already running server may be used. This never loads one.
pub fn freeze_model(
    bundle_path: &Path,
    bundle_hash: &str,
    rules_path: &Path,
    rules_hash: &str,
    out: &Path,
    window: &str,
    server_owner: ServerOwner,
) -> Result<ModelReceipt> {
    use std::os::unix::fs::MetadataExt;
    let fd = fs::metadata("/proc/self/fd/9").map_err(|_| failed("gpu_lease_missing"))?;
    let lock =
        fs::metadata("/tmp/ovrin-gpu-lease.lock").map_err(|_| failed("gpu_lease_missing"))?;
    let owner = fs::read_to_string("/tmp/ovrin-gpu-lease.owner")
        .map_err(|_| failed("gpu_lease_missing"))?;
    if fd.dev() != lock.dev()
        || fd.ino() != lock.ino()
        || !owner.starts_with("lorengine-memory-back L05 ")
        || !owner
            .split_whitespace()
            .any(|s| s == format!("PID={}", server_owner.lease_pid))
        || window.is_empty()
    {
        return Err(failed("gpu_lease_missing"));
    }
    let bundle = load_bundle(bundle_path, bundle_hash)?;
    let counts_path = out
        .parent()
        .ok_or_else(invalid)?
        .join("model-v3-token-counts.json");
    let counts_bytes = fs::read(&counts_path).at(&counts_path)?;
    let counts: tokens::Counts = serde_json::from_slice(&counts_bytes)?;
    counts.validate(&bundle, bundle_hash)?;
    let parent = out.parent().ok_or_else(invalid)?;
    let fixtures_path = parent.join("model-v3-cpu-fixtures.json");
    let fixtures_bytes = fs::read(&fixtures_path).at(&fixtures_path)?;
    let fixtures: Value = serde_json::from_slice(&fixtures_bytes)?;
    let cpu_path = parent.join("model-v3-cpu-rehearsal.json");
    let cpu_bytes = fs::read(&cpu_path).at(&cpu_path)?;
    let cpu: Value = serde_json::from_slice(&cpu_bytes)?;
    rehearsal::validate(&bundle, &counts, &fixtures, &cpu, &hash(&fixtures_bytes))?;
    if hash(&fs::read(rules_path).at(rules_path)?) != rules_hash {
        return Err(failed("rule_prediction_hash_mismatch"));
    }
    if bundle.items.len() != 343
        || bundle.items.iter().map(|i| i.packets.len()).sum::<usize>() != 743
    {
        return Err(failed("prediction_count_mismatch"));
    }
    if out.exists() {
        return Err(failed("output_exists"));
    }
    // Fixed by the frozen packet universe, before inference and independently of labels.
    let mut classes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for item in &bundle.items {
        for p in &item.packets {
            let universe = classes.entry(kind_name(p.kind).into()).or_default();
            universe.extend(p.candidates.iter().map(|c| c.id.clone()));
            if matches!(p.kind, LabelKind::Subject | LabelKind::Project) {
                universe.insert("other".into());
                universe.insert("unknown".into());
            }
        }
    }
    let classes_bytes = serde_json::to_vec(&classes)?;
    let started = Instant::now();
    let deadline = started + Duration::from_secs(1710);
    let mut ready = false;
    while started.elapsed() < Duration::from_secs(60) {
        if !owned_server(&server_owner) {
            break;
        }
        if curl("/health", None, Duration::from_secs(2), None).is_ok() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let startup_ms = started.elapsed().as_millis();
    // Synthetic warm-up is outside call timing/scoring. The outer lease deadline still bounds it.
    let warmup_start = Instant::now();
    let mut warmup_diagnostics = Diagnostics::default();
    let warmup_valid = ready
        && warmup(
            deadline,
            &fixtures
                .as_array()
                .ok_or_else(invalid)?
                .last()
                .ok_or_else(invalid)?["request"],
            |req, timeout| {
                if !owned_server(&server_owner) {
                    return Err(Failure::Unavailable);
                }
                curl(
                    "/v1/systemone",
                    Some(req),
                    timeout,
                    Some(&mut warmup_diagnostics),
                )
            },
        );
    let warmup_ms = warmup_start.elapsed().as_millis();
    let mut result = if warmup_valid {
        run(
            &bundle,
            500,
            deadline,
            Duration::from_secs(counts.per_call_seconds),
            |request, timeout, diagnostics| {
                if !owned_server(&server_owner) {
                    return Err(Failure::Unavailable);
                }
                curl("/v1/systemone", Some(request), timeout, Some(diagnostics))
            },
        )?
    } else {
        Run {
            predictions: bundle
                .items
                .iter()
                .map(|i| unavailable(i, Failure::Unavailable))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect(),
            calls: Vec::new(),
        }
    };
    for call in &mut result.calls {
        call.cpu_input_tokens = Some(
            counts.items[(call.call - 1) % counts.items.len()]
                .questions
                .values()
                .sum(),
        );
    }
    let bytes = serde_json::to_vec(&result.predictions)?;
    let valid = result.calls.iter().filter(|c| c.valid).count();
    let disagreements = result.calls.iter().filter(|c| c.repeat_changed).count();
    let executable = std::env::current_exe().map_err(|_| invalid())?;
    let receipt = ModelReceipt {
        schema: "lorengine.model-prediction-freeze/v1".into(),
        records: result.predictions.len(),
        predictions_sha256: hash(&bytes),
        bundle_sha256: bundle_hash.into(),
        rule_predictions_sha256: rules_hash.into(),
        classes_sha256: hash(&classes_bytes),
        model_version: MODEL_VERSION.into(),
        executable_sha256: hash(&fs::read(&executable).at(&executable)?),
        attempted_calls: result.calls.len(),
        valid_calls: valid,
        stability_500_pass: valid == 500 && disagreements == 0,
        repeat_disagreements: disagreements,
        startup_ms,
        warmup_ms,
        warmup_valid,
        warmup_http_status: warmup_diagnostics.http_status,
        warmup_error_class: warmup_diagnostics
            .error_class
            .or(if warmup_valid {
                None
            } else if ready {
                Some("invalid_warmup_response")
            } else {
                Some("server_unavailable")
            })
            .map(str::to_owned),
        token_counts_sha256: hash(&counts_bytes),
        cpu_rehearsal_sha256: hash(&cpu_bytes),
        synthetic_fixtures_sha256: hash(&fixtures_bytes),
        per_call_seconds: counts.per_call_seconds,
        frozen_unix_seconds: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| invalid())?
            .as_secs(),
        window: window.into(),
    };
    let stage = out.with_file_name(format!(".l05-model-{}", uuid::Uuid::new_v4()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&stage)
        .at(&stage)?;
    let published = (|| -> Result<()> {
        write_new(&stage.join("predictions.json"), &bytes)?;
        write_new(&stage.join("classes.json"), &classes_bytes)?;
        write_new(
            &stage.join("calls.json"),
            &serde_json::to_vec(&result.calls)?,
        )?;
        write_new(&stage.join("FREEZE.json"), &serde_json::to_vec(&receipt)?)?;
        if out.exists() {
            return Err(failed("output_exists"));
        }
        fs::rename(&stage, out).at(out)?;
        Ok(())
    })();
    if published.is_err() {
        let _ = fs::remove_dir_all(&stage);
    }
    published?;
    Ok(receipt)
}
#[cfg(test)]
mod tests;
