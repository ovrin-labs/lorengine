//! Bounded, in-process decisions. Rules remain the default until independent admission.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, time::Instant};

pub mod checkpoint;
mod evaluation;
mod model;
pub use evaluation::{admit, AdmissionRecord, Score};
pub use model::{check_training_request, train, Candidate, TrainingRecord, TrainingRequest};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Point {
    Admission,
    Padding,
    TurnState,
}
impl Point {
    pub fn labels(self) -> &'static [&'static str] {
        match self {
            Self::Admission => &["embed", "list_only"],
            Self::Padding => &["substantive", "padding"],
            Self::TurnState => &[
                "finished",
                "working",
                "waiting_on_job",
                "asking",
                "refused",
                "looping",
            ],
        }
    }
    pub fn margin(self) -> f64 {
        if self == Self::TurnState {
            0.015
        } else {
            0.01
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Input {
    pub point: Point,
    pub path: String,
    pub text: String,
    pub bytes: u64,
    /// Citation, navigation and licensing requests preserve padding.
    pub preserve_padding: bool,
}
impl Input {
    pub fn text(point: Point, text: impl Into<String>) -> Self {
        Self {
            point,
            path: String::new(),
            text: text.into(),
            bytes: 0,
            preserve_padding: false,
        }
    }
    pub(crate) fn bounded_path(&self) -> &str {
        let mut end = self.path.len().min(2048);
        while !self.path.is_char_boundary(end) {
            end -= 1;
        }
        &self.path[..end]
    }
    pub(crate) fn bounded_text(&self) -> &str {
        let mut end = self.text.len().min(2048);
        while !self.text.is_char_boundary(end) {
            end -= 1;
        }
        &self.text[..end]
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum By {
    Rule,
    Model(String),
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Verdict {
    pub label: String,
    pub confidence: f64,
    pub by: By,
    pub fallback: Option<String>,
}
pub trait Decider {
    fn point(&self) -> Point;
    fn name(&self) -> &str;
    fn version(&self) -> &str;
    fn licence(&self) -> &str;
    fn decide(&self, input: &Input) -> Verdict;
}
#[derive(Debug, Clone, Copy)]
pub struct Rule(pub Point);
impl Decider for Rule {
    fn point(&self) -> Point {
        self.0
    }
    fn name(&self) -> &str {
        "rust-rule"
    }
    fn version(&self) -> &str {
        "T24-v1"
    }
    fn licence(&self) -> &str {
        "Apache-2.0"
    }
    fn decide(&self, input: &Input) -> Verdict {
        let t = input.bounded_text().to_lowercase();
        let words: Vec<_> = t.split_whitespace().collect();
        let unique = words.iter().collect::<BTreeSet<_>>().len();
        let variety = unique as f64 / words.len().max(1) as f64;
        let lines: Vec<_> = t.lines().filter(|l| !l.trim().is_empty()).collect();
        let repeated =
            lines.len() > 3 && lines.iter().collect::<BTreeSet<_>>().len() * 2 < lines.len();
        let label = match self.0 {
            Point::Admission => {
                let extension = input.bounded_path().rsplit('.').next().unwrap_or("");
                let mut counts = [0usize; 256];
                for b in t.bytes() {
                    counts[b as usize] += 1;
                }
                let entropy: f64 = counts
                    .iter()
                    .filter(|&&n| n > 0)
                    .map(|&n| {
                        let p = n as f64 / t.len().max(1) as f64;
                        -p * p.log2()
                    })
                    .sum();
                if input.bytes > 1_000_000
                    || t.contains('\0')
                    || entropy > 7.0
                    || lines.iter().any(|l| l.len() > 800)
                    || input
                        .path
                        .split('/')
                        .any(|s| matches!(s, "reports" | "research" | "scratch"))
                {
                    "list_only"
                } else if matches!(
                    extension,
                    "rs" | "qml" | "toml" | "sql" | "sh" | "md" | "txt"
                ) {
                    "embed"
                } else {
                    "list_only"
                }
            }
            Point::Padding => {
                let licence =
                    t.contains("permission is hereby granted") || t.contains("all rights reserved");
                let table = lines.len() > 2 && lines.iter().all(|l| l.starts_with('|'));
                if !input.preserve_padding
                    && (licence || repeated || table || (words.len() > 20 && variety < 0.2))
                {
                    "padding"
                } else {
                    "substantive"
                }
            }
            Point::TurnState => {
                // Latest visible state only: older scrollback cannot outweigh the last marker.
                let tail = &lines[lines.len().saturating_sub(8)..];
                let tail = tail.join("\n");
                if [
                    "i cannot comply",
                    "i can't help",
                    "i refuse",
                    "unable to assist",
                ]
                .iter()
                .any(|s| tail.contains(s))
                {
                    "refused"
                } else if tail.contains("waiting for")
                    || tail.contains("waiting on")
                    || tail.contains("polling")
                {
                    "waiting_on_job"
                } else if tail.contains("choose an option")
                    || tail.contains("awaiting input")
                    || tail.contains("[y/n]")
                {
                    "asking"
                } else if tail.contains("running")
                    || tail.contains("thinking")
                    || tail.contains("considering")
                {
                    "working"
                } else if repeated {
                    "looping"
                } else if tail.contains("going idle")
                    || tail.contains("done")
                    || tail.trim_end().ends_with('❯')
                {
                    "finished"
                } else {
                    "working"
                }
            }
        };
        Verdict {
            label: label.into(),
            confidence: 1.0,
            by: By::Rule,
            fallback: None,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Example {
    pub input: Input,
    pub label: String,
    pub group: String,
}

/// Decode a frozen JSONL pool; raw bytes, not this normalized view, bind the evaluation hash.
pub fn read_pool(point: Point, bytes: &[u8]) -> crate::Result<Vec<Example>> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| crate::Error::InvalidInput("pool is not UTF-8".into()))?;
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let v: serde_json::Value = serde_json::from_str(line)?;
            let field = |name| {
                v.get(name)
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_owned()
            };
            let label = field("label");
            if !point.labels().contains(&label.as_str()) {
                return Err(crate::Error::InvalidInput("unknown decision label".into()));
            }
            Ok(Example {
                input: Input {
                    point,
                    path: field("path"),
                    text: match point {
                        Point::Admission => field("first_line_kind"),
                        Point::Padding => field("text"),
                        Point::TurnState => field("screen"),
                    },
                    bytes: v.get("bytes").and_then(|x| x.as_u64()).unwrap_or(0),
                    preserve_padding: false,
                },
                label,
                group: field("split_group"),
            })
        })
        .collect()
}

/// No campaign candidate is installed implicitly. The reviewing caller owns its registry.
pub fn installed() -> Vec<String> {
    Vec::new()
}
#[derive(Default)]
pub struct Registry {
    models: Vec<Candidate>,
}
impl Registry {
    pub fn installed(&self) -> Vec<String> {
        self.models
            .iter()
            .map(|m| format!("{}@{}", m.name(), m.version()))
            .collect()
    }
    /// A new failing comparison retires the same version immediately.
    pub fn apply(&mut self, candidate: Candidate, record: &AdmissionRecord) -> crate::Result<()> {
        if !record.matches(&candidate) {
            return Err(crate::Error::InvalidInput(
                "admission record/model mismatch".into(),
            ));
        }
        self.models.retain(|m| m.point() != candidate.point());
        if record.admitted() {
            self.models.push(candidate);
        }
        Ok(())
    }
    pub fn decide(&self, input: &Input) -> Verdict {
        let rule = Rule(input.point);
        let Some(model) = self.models.iter().find(|m| m.point() == input.point) else {
            return rule.decide(input);
        };
        let start = Instant::now();
        let v = model.decide(input);
        if start.elapsed().as_micros() > 1000 {
            let mut v = rule.decide(input);
            v.fallback = Some("CPU deadline".into());
            return v;
        }
        v
    }
    /// Retrieve-side seam, called before reranking. Caller keeps provenance beside the chunk.
    /// The padding decision alone, without its receipt (the prompt path keeps no receipt).
    pub fn retains(&self, chunk: &crate::types::Chunk) -> bool {
        let mut input = Input::text(Point::Padding, &chunk.content);
        input.path.clone_from(&chunk.file_path);
        self.decide(&input).label != "padding"
    }
    pub fn padding(
        &self,
        chunk: &crate::types::Chunk,
        preserve: bool,
    ) -> crate::Result<(bool, String)> {
        let mut input = Input::text(Point::Padding, &chunk.content);
        input.path.clone_from(&chunk.file_path);
        input.preserve_padding = preserve;
        let start = Instant::now();
        let verdict = self.decide(&input);
        let retain = verdict.label != "padding" || preserve;
        Ok((
            retain,
            receipt_line(&input, &verdict, start.elapsed().as_nanos())?,
        ))
    }
}
pub fn receipt_line(input: &Input, verdict: &Verdict, latency_ns: u128) -> crate::Result<String> {
    let bytes = serde_json::to_vec(input)?;
    Ok(serde_json::to_string(
        &serde_json::json!({"point":input.point,"input_blake3":blake3::hash(&bytes).to_hex().as_str(),
        "label":verdict.label,"confidence":verdict.confidence,"by":verdict.by,"fallback":verdict.fallback,"latency_ns":latency_ns}),
    )?)
}
