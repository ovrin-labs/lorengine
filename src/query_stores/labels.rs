//! Checkpoint-only labels choose among extracted candidates. They never create source facts.
use serde::{Deserialize, Serialize};

pub const SCHEMA: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceIdentity {
    pub id: String,
    /// Content fingerprint of the admitted source, not its path or modification time alone.
    pub generation: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelKind {
    Subject,
    Project,
    Substantive,
    AdmissionRecommendation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateLabel {
    pub id: String,
    pub value: String,
    /// Source span supporting the candidate; labels cannot assert a read or successful edit.
    pub locator: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Selection {
    Candidate(String),
    Other,
    Unknown,
    Abstain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "version", rename_all = "snake_case")]
pub enum Producer {
    Rule(String),
    Model(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabelRecord {
    pub schema: u32,
    pub source: SourceIdentity,
    pub kind: LabelKind,
    pub candidates: Vec<CandidateLabel>,
    pub selected: Selection,
    pub producer: Producer,
    /// Independent admission identity; never grants admission by its presence alone.
    pub evaluation: Option<String>,
    /// Diagnostic only; not a calibrated confidence or admission grant.
    pub unvalidated_score: Option<f64>,
    pub locator: String,
    pub failure_reason: Option<String>,
}

impl LabelRecord {
    /// The caller supplies its current independently extracted candidates and source fingerprint.
    /// Missing/stale/malformed/abstaining output always returns None: keep the rule baseline.
    pub fn selected<'a>(
        &'a self,
        source: &SourceIdentity,
        kind: LabelKind,
        candidates: &[CandidateLabel],
        admitted_model: Option<(&str, &str)>,
    ) -> Option<&'a CandidateLabel> {
        if let Producer::Model(version) = &self.producer {
            if admitted_model != self.evaluation.as_deref().map(|e| (version.as_str(), e))
                || admitted_model.is_none()
            {
                return None;
            }
        }
        if self.schema != SCHEMA
            || &self.source != source
            || self.kind != kind
            || source.id.is_empty()
            || source.generation.is_empty()
            || self.candidates != candidates
            || self.failure_reason.is_some()
            || self.locator.is_empty()
            || self.unvalidated_score.is_some_and(|n| !n.is_finite())
            || match &self.producer {
                Producer::Rule(v) | Producer::Model(v) => v.is_empty(),
            }
        {
            return None;
        }
        let Selection::Candidate(id) = &self.selected else {
            return None;
        };
        let mut ids = std::collections::BTreeSet::new();
        if candidates.iter().any(|c| {
            c.id.is_empty() || c.value.is_empty() || c.locator.is_empty() || !ids.insert(&c.id)
        }) {
            return None;
        }
        self.candidates.iter().find(|c| &c.id == id)
    }
}

/// Decode with the same fallback used for a missing record; no model or retry is invoked.
pub fn decode(bytes: Option<&[u8]>) -> Option<LabelRecord> {
    serde_json::from_slice(bytes?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn valid_choice_and_every_failure_keep_source_authority() {
        let source = SourceIdentity {
            id: "synthetic-session".into(),
            generation: "sha256:one".into(),
        };
        let candidates = vec![CandidateLabel {
            id: "a".into(),
            value: "Lorengine".into(),
            locator: "turn:4".into(),
        }];
        let mut record = LabelRecord {
            schema: SCHEMA,
            source: source.clone(),
            kind: LabelKind::Subject,
            candidates: candidates.clone(),
            selected: Selection::Candidate("a".into()),
            producer: Producer::Rule("test-only".into()),
            evaluation: None,
            unvalidated_score: Some(0.5),
            locator: "turn:4".into(),
            failure_reason: None,
        };
        assert_eq!(
            record.selected(&source, LabelKind::Subject, &candidates, None),
            Some(&candidates[0])
        );
        record.producer = Producer::Model("model-v1".into());
        record.evaluation = Some("evaluation-v1".into());
        assert!(record
            .selected(&source, LabelKind::Subject, &candidates, None)
            .is_none());
        assert!(record
            .selected(
                &source,
                LabelKind::Subject,
                &candidates,
                Some(("other", "evaluation-v1"))
            )
            .is_none());
        assert_eq!(
            record.selected(
                &source,
                LabelKind::Subject,
                &candidates,
                Some(("model-v1", "evaluation-v1"))
            ),
            Some(&candidates[0])
        );
        record.producer = Producer::Rule("rule-v1".into());
        assert!(decode(None).is_none());
        assert!(decode(Some(b"invalid")).is_none());
        assert!(record
            .selected(
                &SourceIdentity {
                    generation: "new".into(),
                    ..source.clone()
                },
                LabelKind::Subject,
                &candidates,
                None
            )
            .is_none());
        assert!(record
            .selected(&source, LabelKind::Project, &candidates, None)
            .is_none());
        for selection in [
            Selection::Other,
            Selection::Unknown,
            Selection::Abstain,
            Selection::Candidate("invented".into()),
        ] {
            record.selected = selection;
            assert!(record
                .selected(&source, LabelKind::Subject, &candidates, None)
                .is_none());
        }
        record.selected = Selection::Candidate("a".into());
        record.failure_reason = Some("timeout".into());
        assert!(record
            .selected(&source, LabelKind::Subject, &candidates, None)
            .is_none());
        record.failure_reason = None;
        record.candidates[0].value = "invented subject".into();
        assert!(record
            .selected(&source, LabelKind::Subject, &candidates, None)
            .is_none());
    }
}
