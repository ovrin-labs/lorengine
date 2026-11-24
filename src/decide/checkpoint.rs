//! Checkpoint choices and text-free evaluation using the shared label contract.
//! Explicit extraction is in job; no model/network launcher or automatic publication.
pub mod job;
use crate::query_stores::labels::{
    CandidateLabel, LabelKind, LabelRecord, Producer, Selection, SourceIdentity, SCHEMA,
};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const RULE_VERSION: &str = "memory-back-checkpoint-rules-v1";

/// Candidate values may contain source words: this packet is private storage only.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChoicePacket {
    pub schema: u32,
    pub source: SourceIdentity,
    pub kind: LabelKind,
    pub candidates: Vec<CandidateLabel>,
    pub locator: String,
}

/// Stable across sessions for the same normalized value, never a positional answer key.
pub fn candidate_id(kind: LabelKind, value: &str) -> String {
    let normalized = value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let tag = match kind {
        LabelKind::Subject => "subject",
        LabelKind::Project => "project",
        LabelKind::Substantive => "substantive",
        LabelKind::AdmissionRecommendation => "admission_recommendation",
    };
    format!(
        "sha256:{:x}",
        Sha256::digest(format!("{tag}\0{normalized}"))
    )
}

fn invalid() -> Error {
    // Never format input/candidate/parser/server text into this error.
    Error::InvalidInput("invalid checkpoint choice or evaluation binding".into())
}

impl ChoicePacket {
    pub fn validate(&self) -> Result<()> {
        if self.schema != SCHEMA
            || self.source.id.is_empty()
            || self.source.generation.is_empty()
            || self.locator.is_empty()
            || self.candidates.len() > 253
        {
            return Err(invalid());
        }
        let mut ids = BTreeSet::new();
        for c in &self.candidates {
            if c.value.is_empty()
                || c.value.len() > 2048
                || c.locator.is_empty()
                || c.id != candidate_id(self.kind, &c.value)
                || !ids.insert(&c.id)
            {
                return Err(invalid());
            }
        }
        let values: BTreeSet<_> = self.candidates.iter().map(|c| c.value.as_str()).collect();
        match self.kind {
            LabelKind::Substantive if values != BTreeSet::from(["substantive", "chatter"]) => {
                return Err(invalid())
            }
            LabelKind::AdmissionRecommendation if values != BTreeSet::from(["embed", "skip"]) => {
                return Err(invalid())
            }
            _ => {}
        }
        Ok(())
    }
    pub fn fingerprint(&self) -> Result<String> {
        self.validate()?;
        // Canonical Rust field order, UTF-8 JSON without whitespace.
        Ok(format!(
            "sha256:{:x}",
            Sha256::digest(serde_json::to_vec(self)?)
        ))
    }
    fn check_selection(&self, selection: &Selection) -> Result<()> {
        self.validate()?;
        if let Selection::Candidate(id) = selection {
            if !self.candidates.iter().any(|c| &c.id == id) {
                return Err(invalid());
            }
        }
        Ok(())
    }
    /// Shared record for private checkpoint storage, not promotion authority.
    pub fn record(&self, selected: Selection, producer: Producer) -> Result<LabelRecord> {
        self.check_selection(&selected)?;
        match &producer {
            Producer::Rule(v) | Producer::Model(v) if v.is_empty() => return Err(invalid()),
            _ => {}
        }
        Ok(LabelRecord {
            schema: self.schema,
            source: self.source.clone(),
            kind: self.kind,
            candidates: self.candidates.clone(),
            selected,
            producer,
            evaluation: None,
            unvalidated_score: None,
            locator: self.locator.clone(),
            failure_reason: None,
        })
    }
}

/// No candidate values or raw source words leave the private choice packet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationLabel {
    pub schema: u32,
    pub source: SourceIdentity,
    pub kind: LabelKind,
    pub candidate_packet_sha256: String,
    pub selected: Selection,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabellerExport {
    pub locator: String,
    pub label: EvaluationLabel,
    pub labeller_id: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PredictionExport {
    pub locator: String,
    pub label: EvaluationLabel,
    pub producer: Producer,
    pub unvalidated_score: Option<f64>,
    /// Finite code only, never source/model/server text.
    pub failure: Option<Failure>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Timeout,
    Malformed,
    Unavailable,
}

impl EvaluationLabel {
    pub fn from_selection(packet: &ChoicePacket, selected: Selection) -> Result<Self> {
        packet.check_selection(&selected)?;
        Ok(Self {
            schema: packet.schema,
            source: packet.source.clone(),
            kind: packet.kind,
            candidate_packet_sha256: packet.fingerprint()?,
            selected,
        })
    }
}
pub fn export_labeller(
    packet: &ChoicePacket,
    selected: Selection,
    labeller_id: &str,
) -> Result<LabellerExport> {
    if labeller_id.is_empty() {
        return Err(invalid());
    }
    Ok(LabellerExport {
        locator: packet.locator.clone(),
        label: EvaluationLabel::from_selection(packet, selected)?,
        labeller_id: labeller_id.into(),
    })
}

/// Strip candidate values and free-form failures. Evaluating an unadmitted model
/// never makes LabelRecord::selected accept that model on the retrieval path.
pub fn export_prediction(packet: &ChoicePacket, record: &LabelRecord) -> Result<PredictionExport> {
    if record.schema != packet.schema
        || record.source != packet.source
        || record.kind != packet.kind
        || record.candidates != packet.candidates
        || record.locator != packet.locator
        || record.unvalidated_score.is_some_and(|n| !n.is_finite())
        || match &record.producer {
            Producer::Rule(v) | Producer::Model(v) => v.is_empty(),
        }
    {
        return Err(invalid());
    }
    let failure = record.failure_reason.as_ref().map(|_| Failure::Malformed);
    let selected = if failure.is_some() {
        Selection::Abstain
    } else {
        record.selected.clone()
    };
    Ok(PredictionExport {
        locator: packet.locator.clone(),
        label: EvaluationLabel::from_selection(packet, selected)?,
        producer: record.producer.clone(),
        unvalidated_score: record.unvalidated_score,
        failure,
    })
}

/// Rule/model get identical runtime text and candidates. Text is borrowed, not logged.
/// Path and byte count are deterministic source facts, never inferred permissions.
pub fn rule(packet: &ChoicePacket, text: &str, path: &str, bytes: u64) -> Result<LabelRecord> {
    packet.validate()?;
    if text.len() > 32768 {
        return Err(invalid());
    }
    let lower = text.to_lowercase();
    let wanted = match packet.kind {
        LabelKind::Subject | LabelKind::Project => None,
        LabelKind::Substantive => {
            let work = [
                "implement",
                "fix",
                "test",
                "build",
                "review",
                "decision",
                "commit",
                "failed",
                "report",
            ]
            .iter()
            .any(|term| {
                lower
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|w| w == *term)
            });
            Some(if work { "substantive" } else { "chatter" })
        }
        LabelKind::AdmissionRecommendation => {
            use super::{Decider, Input, Point, Rule};
            let mut input = Input::text(Point::Admission, text);
            input.path = path.into();
            input.bytes = bytes;
            Some(if Rule(Point::Admission).decide(&input).label == "embed" {
                "embed"
            } else {
                "skip"
            })
        }
    };
    let selected = if let Some(value) = wanted {
        packet
            .candidates
            .iter()
            .find(|c| c.value == value)
            .map(|c| Selection::Candidate(c.id.clone()))
            .unwrap_or(Selection::Unknown)
    } else {
        let tokens: Vec<_> = lower
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect();
        let mut ranked: Vec<_> = packet
            .candidates
            .iter()
            .filter_map(|c| {
                let value = c.value.to_lowercase();
                let terms: Vec<_> = value
                    .split(|x: char| !x.is_alphanumeric())
                    .filter(|s| !s.is_empty())
                    .collect();
                let count = if terms.is_empty() {
                    0
                } else {
                    tokens
                        .windows(terms.len())
                        .filter(|w| *w == terms.as_slice())
                        .count()
                };
                (count > 0).then_some((count, c))
            })
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
        ranked
            .first()
            .map(|(_, c)| Selection::Candidate(c.id.clone()))
            .unwrap_or(Selection::Unknown)
    };
    packet.record(selected, Producer::Rule(RULE_VERSION.into()))
}

#[derive(Debug, Serialize)]
pub struct DimensionScore {
    pub examples: usize,
    pub accuracy: f64,
    pub macro_f1: f64,
    pub per_class_f1: BTreeMap<String, f64>,
    pub support: BTreeMap<String, usize>,
    pub unresolved: usize,
}
fn class(s: &Selection) -> Option<String> {
    match s {
        Selection::Candidate(id) => Some(id.clone()),
        Selection::Other => Some("other".into()),
        Selection::Unknown => Some("unknown".into()),
        Selection::Abstain => None,
    }
}
fn valid_hash(s: &str) -> bool {
    s.strip_prefix("sha256:")
        .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}
/// Unresolved/failed output earns no credit; all supplied examples stay in the denominator.
pub fn score(
    truth: &[LabellerExport],
    predictions: &[PredictionExport],
    class_universe: &[String],
) -> Result<DimensionScore> {
    if truth.is_empty() || truth.len() != predictions.len() || truth.len() > 5000 {
        return Err(invalid());
    }
    let kind = truth[0].label.kind;
    let mut seen = BTreeSet::new();
    let mut pairs = Vec::new();
    let classes: BTreeSet<_> = class_universe.iter().cloned().collect();
    let mut unresolved = 0;
    if classes.is_empty()
        || classes.len() != class_universe.len()
        || classes
            .iter()
            .any(|c| c != "other" && c != "unknown" && !valid_hash(c))
    {
        return Err(invalid());
    }
    for (t, p) in truth.iter().zip(predictions) {
        if t.locator != p.locator
            || t.labeller_id.is_empty()
            || t.label.schema != SCHEMA
            || p.label.schema != SCHEMA
            || t.label.kind != kind
            || t.label.kind != p.label.kind
            || t.label.source != p.label.source
            || t.label.source.id.is_empty()
            || t.label.source.generation.is_empty()
            || t.label.candidate_packet_sha256 != p.label.candidate_packet_sha256
            || !valid_hash(&t.label.candidate_packet_sha256)
            || !seen.insert((t.label.source.id.clone(), t.locator.clone()))
            || p.unvalidated_score.is_some_and(|n| !n.is_finite())
        {
            return Err(invalid());
        }
        let tc = class(&t.label.selected);
        let pc = if p.failure.is_none() {
            class(&p.label.selected)
        } else {
            None
        };
        unresolved += usize::from(tc.is_none());
        if tc.as_ref().is_some_and(|c| !classes.contains(c))
            || pc.as_ref().is_some_and(|c| !classes.contains(c))
        {
            return Err(invalid());
        }
        pairs.push((tc, pc));
    }
    let mut f1 = BTreeMap::new();
    let mut support = BTreeMap::new();
    for c in classes {
        let tp = pairs
            .iter()
            .filter(|(t, p)| t.as_ref() == Some(&c) && p.as_ref() == Some(&c))
            .count();
        let fp = pairs
            .iter()
            .filter(|(t, p)| t.as_ref() != Some(&c) && p.as_ref() == Some(&c))
            .count();
        let fn_ = pairs
            .iter()
            .filter(|(t, p)| t.as_ref() == Some(&c) && p.as_ref() != Some(&c))
            .count();
        support.insert(c.clone(), tp + fn_);
        f1.insert(c, 2.0 * tp as f64 / (2 * tp + fp + fn_).max(1) as f64);
    }
    Ok(DimensionScore {
        examples: truth.len(),
        accuracy: pairs.iter().filter(|(t, p)| t.is_some() && t == p).count() as f64
            / truth.len() as f64,
        macro_f1: f1.values().sum::<f64>() / f1.len().max(1) as f64,
        per_class_f1: f1,
        support,
        unresolved,
    })
}
/// Freeze on the full eligible labelled pool before evaluating either split; ties choose embed.
pub fn minority_class(truth: &[LabellerExport]) -> Result<String> {
    let embed = candidate_id(LabelKind::AdmissionRecommendation, "embed");
    let skip = candidate_id(LabelKind::AdmissionRecommendation, "skip");
    let mut counts = [0usize; 2];
    for t in truth {
        if t.label.kind != LabelKind::AdmissionRecommendation {
            return Err(invalid());
        }
        match &t.label.selected {
            Selection::Candidate(id) if *id == embed => counts[0] += 1,
            Selection::Candidate(id) if *id == skip => counts[1] += 1,
            Selection::Abstain => {}
            _ => return Err(invalid()),
        }
    }
    if counts.contains(&0) {
        return Err(invalid());
    }
    Ok(if counts[0] <= counts[1] { embed } else { skip })
}
/// Campaign comparison only, never model installation or corpus admission authority.
pub fn passes_bar(
    rule: f64,
    model: f64,
    downstream_gain: f64,
    policy_violations: usize,
    privacy_violations: usize,
    unresolved: usize,
) -> bool {
    [rule, model, downstream_gain].iter().all(|n| n.is_finite())
        && (0.0..=1.0).contains(&rule)
        && (0.0..=1.0).contains(&model)
        && model - rule + 1e-12 >= 0.10
        && downstream_gain > 0.0
        && policy_violations == 0
        && privacy_violations == 0
        && unresolved == 0
}
#[cfg(test)]
mod tests;
