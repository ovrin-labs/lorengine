use super::*;
use crate::error::IoContext;
use std::{path::Path, time::Instant};
const DIM: usize = 512;
fn thread_cpu_ns() -> crate::Result<u64> {
    let path = Path::new("/proc/thread-self/schedstat");
    let text = std::fs::read_to_string(path).at(path)?;
    text.split_whitespace()
        .next()
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| crate::Error::InvalidInput("invalid thread CPU accounting".into()))
}
const LICENCE: &str = "Apache-2.0";
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrainingRequest {
    pub device: String,
    pub ledger_id: Option<String>,
    pub seed: u64,
    pub epochs: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrainingRecord {
    pub device: String,
    pub ledger_id: Option<String>,
    pub seed: u64,
    pub epochs: usize,
    pub data_blake3: String,
    pub examples: usize,
    pub group_blake3: BTreeSet<String>,
    pub cpu_seconds: f64,
}
/// Preflight only. The caller supplies IDs read from the authoritative ledger, never model text.
pub fn check_training_request(
    request: &TrainingRequest,
    ledger_ids: &BTreeSet<String>,
) -> crate::Result<TrainingRecord> {
    if !matches!(request.device.as_str(), "cpu" | "gpu") {
        return Err(crate::Error::InvalidInput("unknown training device".into()));
    }
    if request.device == "gpu"
        && !request
            .ledger_id
            .as_ref()
            .is_some_and(|id| ledger_ids.contains(id))
    {
        return Err(crate::Error::InvalidInput(
            "GPU training requires an existing ledger entry".into(),
        ));
    }
    if request.epochs == 0 || request.epochs > 200 {
        return Err(crate::Error::InvalidInput(
            "epochs outside bounded training budget".into(),
        ));
    }
    Ok(TrainingRecord {
        device: request.device.clone(),
        ledger_id: request.ledger_id.clone(),
        seed: request.seed,
        epochs: request.epochs,
        data_blake3: String::new(),
        examples: 0,
        group_blake3: BTreeSet::new(),
        cpu_seconds: 0.0,
    })
}
#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    point: Point,
    licence: String,
    weights: Vec<Vec<f64>>,
    version: String,
    threshold: f64,
    training: TrainingRecord,
}
fn features(input: &Input) -> Vec<(usize, f64)> {
    let mut counts = std::collections::BTreeMap::<usize, f64>::new();
    let mut add = |token: &[u8]| {
        let hash = blake3::hash(token);
        let ix =
            u16::from_le_bytes([hash.as_bytes()[0], hash.as_bytes()[1]]) as usize % (DIM - 1) + 1;
        *counts.entry(ix).or_default() += 1.0;
    };
    // Limit path as well as text so runtime is independent of arbitrary external input size.
    for token in
        input.path.as_bytes()[..input.path.len().min(2048)].split(|b| !b.is_ascii_alphanumeric())
    {
        if !token.is_empty() {
            add(token);
        }
    }
    if let Some(ext) = input.bounded_path().rsplit('.').next() {
        add(&ext.as_bytes()[..ext.len().min(64)]);
    }
    for tri in input.bounded_text().to_lowercase().as_bytes().windows(3) {
        add(tri);
    }
    let norm = counts.values().map(|x| x * x).sum::<f64>().sqrt().max(1.0);
    let mut result = vec![(0, 1.0)];
    result.extend(counts.into_iter().map(|(i, x)| (i, x / norm)));
    result
}
pub(crate) fn next(seed: &mut u64) -> u64 {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *seed
}
fn probabilities(weights: &[Vec<f64>], x: &[(usize, f64)]) -> Vec<f64> {
    let mut logits: Vec<_> = weights
        .iter()
        .map(|row| x.iter().map(|&(i, v)| row[i] * v).sum::<f64>())
        .collect();
    let max = logits.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    for l in &mut logits {
        *l = (*l - max).exp();
    }
    let sum: f64 = logits.iter().sum();
    for l in &mut logits {
        *l /= sum;
    }
    logits
}
/// CPU implementation only. GPU permission can be checked separately, never executes a device job here.
pub fn train(
    point: Point,
    raw_jsonl: &[u8],
    request: &TrainingRequest,
    ledger_ids: &BTreeSet<String>,
) -> crate::Result<Candidate> {
    let mut record = check_training_request(request, ledger_ids)?;
    if request.device != "cpu" {
        return Err(crate::Error::UnsupportedCapability(
            "this trainer has no GPU backend".into(),
        ));
    }
    let data = read_pool(point, raw_jsonl)?;
    if data.is_empty() || data.len() > 10_000 {
        return Err(crate::Error::InvalidInput(
            "training set outside bounded budget".into(),
        ));
    }
    let start = Instant::now();
    let cpu_start = thread_cpu_ns()?;
    record.data_blake3 = blake3::hash(raw_jsonl).to_hex().to_string();
    record.examples = data.len();
    record.group_blake3 = data
        .iter()
        .filter(|e| !e.group.is_empty())
        .map(|e| blake3::hash(e.group.as_bytes()).to_hex().to_string())
        .collect();
    let labels = point.labels();
    let xs: Vec<_> = data.iter().map(|e| features(&e.input)).collect();
    let mut seed = request.seed;
    let mut weights = vec![vec![0.0; DIM]; labels.len()];
    for row in &mut weights {
        for w in row {
            *w = (next(&mut seed) as f64 / u64::MAX as f64 - 0.5) * 0.001;
        }
    }
    let mut order: Vec<_> = (0..data.len()).collect();
    for _ in 0..request.epochs {
        if start.elapsed().as_secs() >= 240 {
            return Err(crate::Error::InvalidInput(
                "CPU training budget exhausted".into(),
            ));
        }
        for i in (1..order.len()).rev() {
            let j = (next(&mut seed) % (i as u64 + 1)) as usize;
            order.swap(i, j);
        }
        for &n in &order {
            let probs = probabilities(&weights, &xs[n]);
            for (class, row) in weights.iter_mut().enumerate() {
                let error = probs[class] - f64::from(labels[class] == data[n].label);
                for &(i, v) in &xs[n] {
                    row[i] -= 0.2 * (error * v + 0.0001 * row[i]);
                }
            }
        }
    }
    let mut hash = blake3::Hasher::new();
    hash.update(b"T24-logistic-v1");
    hash.update(record.data_blake3.as_bytes());
    hash.update(&request.seed.to_le_bytes());
    hash.update(&(request.epochs as u64).to_le_bytes());
    hash.update(&[point as u8]);
    hash.update(&0.7f64.to_le_bytes());
    for row in &weights {
        for w in row {
            hash.update(&w.to_le_bytes());
        }
    }
    record.cpu_seconds = thread_cpu_ns()?.saturating_sub(cpu_start) as f64 / 1_000_000_000.0;
    Ok(Candidate {
        point,
        licence: LICENCE.into(),
        weights,
        version: hash.finalize().to_hex().to_string(),
        threshold: 0.7,
        training: record,
    })
}
#[derive(Deserialize)]
struct CandidateFile {
    point: Point,
    licence: String,
    weights: Vec<Vec<f64>>,
    version: String,
    threshold: f64,
    training: TrainingRecord,
}
impl Candidate {
    pub fn training(&self) -> &TrainingRecord {
        &self.training
    }

    pub fn save(&self, path: &Path) -> crate::Result<()> {
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() >= 1_000_000 {
            return Err(crate::Error::InvalidInput("candidate exceeds 1 MB".into()));
        }
        std::fs::write(path, bytes).at(path)
    }
    /// Expose weights only through a validated artifact. Loading does not admit or install it.
    pub fn load(path: &Path) -> crate::Result<Self> {
        let bytes = std::fs::read(path).at(path)?;
        if bytes.len() >= 1_000_000 {
            return Err(crate::Error::InvalidInput("candidate exceeds 1 MB".into()));
        }
        let stored: CandidateFile = serde_json::from_slice(&bytes)?;
        let model = Self {
            point: stored.point,
            licence: stored.licence,
            weights: stored.weights,
            version: stored.version,
            threshold: stored.threshold,
            training: stored.training,
        };
        if model.weights.len() != model.point.labels().len()
            || model
                .weights
                .iter()
                .any(|r| r.len() != DIM || r.iter().any(|w| !w.is_finite()))
            || !model.threshold.is_finite()
            || !(0.0..=1.0).contains(&model.threshold)
        {
            return Err(crate::Error::InvalidInput(
                "invalid classifier weights".into(),
            ));
        }
        Ok(model)
    }
    pub(crate) fn artifact_hash(&self) -> String {
        let mut h = blake3::Hasher::new();
        h.update(self.version.as_bytes());
        h.update(&[self.point as u8]);
        h.update(self.licence.as_bytes());
        h.update(&self.threshold.to_le_bytes());
        for row in &self.weights {
            for w in row {
                h.update(&w.to_le_bytes());
            }
        }
        h.finalize().to_hex().to_string()
    }
}
impl Decider for Candidate {
    fn point(&self) -> Point {
        self.point
    }
    fn name(&self) -> &str {
        "hashed-logistic-A"
    }
    fn version(&self) -> &str {
        &self.version
    }
    fn licence(&self) -> &str {
        &self.licence
    }
    fn decide(&self, input: &Input) -> Verdict {
        let fallback = |reason: &str| {
            let mut v = Rule(input.point).decide(input);
            v.fallback = Some(reason.into());
            v
        };
        if input.point != self.point {
            return fallback("point mismatch");
        }
        if input.point == Point::Padding && input.preserve_padding {
            return fallback("query preserves padding");
        }
        let probs = probabilities(&self.weights, &features(input));
        let (class, confidence) = probs
            .iter()
            .copied()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .expect("point has labels");
        if confidence < self.threshold {
            return fallback("below abstention threshold");
        }
        Verdict {
            label: self.point.labels()[class].into(),
            confidence,
            by: By::Model(format!("{}@{}", self.name(), self.version())),
            fallback: None,
        }
    }
}
