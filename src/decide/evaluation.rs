use super::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
#[derive(Debug, Clone, Serialize)]
pub struct Score {
    pub macro_f1: f64,
    pub per_class_f1: BTreeMap<String, f64>,
    pub support: BTreeMap<String, usize>,
}
fn score(labels: &[&str], truth: &[usize], prediction: &[usize]) -> Score {
    let mut per_class_f1 = BTreeMap::new();
    let mut support = BTreeMap::new();
    for (class, &label) in labels.iter().enumerate() {
        let mut tp = 0;
        let mut fp = 0;
        let mut fn_ = 0;
        for (&t, &p) in truth.iter().zip(prediction) {
            tp += usize::from(t == class && p == class);
            fp += usize::from(t != class && p == class);
            fn_ += usize::from(t == class && p != class);
        }
        support.insert(label.into(), tp + fn_);
        per_class_f1.insert(
            label.into(),
            2.0 * tp as f64 / (2 * tp + fp + fn_).max(1) as f64,
        );
    }
    Score {
        macro_f1: per_class_f1.values().sum::<f64>() / labels.len() as f64,
        per_class_f1,
        support,
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct AdmissionRecord {
    pub point: Point,
    pub model: String,
    pub version: String,
    pub licence: String,
    pub set_sha256: String,
    pub unix_seconds: u64,
    pub examples: usize,
    pub candidate: Score,
    pub rule: Score,
    pub paired_difference: f64,
    pub bootstrap_95: [f64; 2],
    pub bootstrap_resamples: usize,
    pub candidate_latency_ns: u128,
    pub rule_latency_ns: u128,
    pub latency_calls: usize,
    pub margin: f64,
    pub verdict: String,
    pub reasons: Vec<String>,
    // Never deserialized: only the harness can create the promotion authority.
    admitted: bool,
    artifact_hash: String,
}
impl AdmissionRecord {
    pub fn admitted(&self) -> bool {
        self.admitted
    }
    pub(crate) fn matches(&self, model: &Candidate) -> bool {
        self.artifact_hash == model.artifact_hash()
    }
}
fn latency(decider: &dyn Decider, data: &[Example]) -> u128 {
    let start = Instant::now();
    for n in 0..1000 {
        std::hint::black_box(decider.decide(std::hint::black_box(&data[n % data.len()].input)));
    }
    start.elapsed().as_nanos() / 1000
}
/// Compare on frozen caller-supplied bytes. Training and group overlap fail admission.
/// The independent reviewing seat owns which bytes constitute the frozen test pool.
pub fn admit(
    candidate: &Candidate,
    rule: &Rule,
    raw_jsonl: &[u8],
) -> crate::Result<AdmissionRecord> {
    let point = candidate.point();
    if rule.point() != point {
        return Err(crate::Error::InvalidInput("baseline point mismatch".into()));
    }
    let data = read_pool(point, raw_jsonl)?;
    if data.is_empty() || data.len() > 5000 {
        return Err(crate::Error::InvalidInput(
            "evaluation set outside bounded budget".into(),
        ));
    }
    let labels = point.labels();
    let index = |label: &str| {
        labels
            .iter()
            .position(|&l| l == label)
            .expect("validated label")
    };
    let truth: Vec<_> = data.iter().map(|e| index(&e.label)).collect();
    let predictions: Vec<_> = data
        .iter()
        .map(|e| index(&candidate.decide(&e.input).label))
        .collect();
    let baseline: Vec<_> = data
        .iter()
        .map(|e| index(&rule.decide(&e.input).label))
        .collect();
    let c = score(labels, &truth, &predictions);
    let r = score(labels, &truth, &baseline);
    let difference = c.macro_f1 - r.macro_f1;
    let mut seed = 24;
    let mut differences = Vec::with_capacity(10_000);
    let mut ts = vec![0; data.len()];
    let mut cs = ts.clone();
    let mut rs = ts.clone();
    for _ in 0..10_000 {
        for n in 0..data.len() {
            let i = (model::next(&mut seed) % data.len() as u64) as usize;
            ts[n] = truth[i];
            cs[n] = predictions[i];
            rs[n] = baseline[i];
        }
        differences.push(score(labels, &ts, &cs).macro_f1 - score(labels, &ts, &rs).macro_f1);
    }
    differences.sort_by(f64::total_cmp);
    let interval = [differences[250], differences[9749]];
    let cl = latency(candidate, &data);
    let rl = latency(rule, &data);
    let mut reasons = Vec::new();
    if difference <= point.margin() {
        reasons.push("rule within gain floor".into());
    }
    if interval[0] <= 0.0 {
        reasons.push("paired superiority unproved".into());
    }
    if c.support.values().any(|&n| n < 50) {
        reasons.push("fewer than 50 examples in a class".into());
    }
    if labels
        .iter()
        .any(|l| c.per_class_f1[*l] + 1e-12 < r.per_class_f1[*l])
    {
        reasons.push("class regression".into());
    }
    if cl > 1_000_000 {
        reasons.push("CPU decision deadline exceeded".into());
    }
    if candidate.training().data_blake3 == blake3::hash(raw_jsonl).to_hex().as_str() {
        reasons.push("training bytes reused".into());
    }
    if data.iter().any(|e| {
        !e.group.is_empty()
            && candidate
                .training()
                .group_blake3
                .contains(blake3::hash(e.group.as_bytes()).to_hex().as_str())
    }) {
        reasons.push("training group overlap".into());
    }
    let admitted = reasons.is_empty();
    Ok(AdmissionRecord {
        point,
        model: candidate.name().into(),
        version: candidate.version().into(),
        licence: candidate.licence().into(),
        set_sha256: format!("{:x}", Sha256::digest(raw_jsonl)),
        unix_seconds: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        examples: data.len(),
        candidate: c,
        rule: r,
        paired_difference: difference,
        bootstrap_95: interval,
        bootstrap_resamples: 10_000,
        candidate_latency_ns: cl,
        rule_latency_ns: rl,
        latency_calls: 1000,
        margin: point.margin(),
        verdict: if admitted { "admitted" } else { "not admitted" }.into(),
        reasons,
        admitted,
        artifact_hash: candidate.artifact_hash(),
    })
}
