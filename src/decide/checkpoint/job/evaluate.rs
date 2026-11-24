//! Rules against model on frozen halves, by the metric fixed before labels were opened.
//! Reads only text-free exports and pool locators; writes aggregates only.
use super::*;

/// Paths and expected hashes of every frozen input.
pub struct Inputs<'a> {
    pub labels: (&'a Path, &'a str),
    pub rules: (&'a Path, &'a str),
    pub model: (&'a Path, &'a str),
    pub split: &'a Path,
    pub sessions: &'a Path,
    pub listed: &'a Path,
}
#[derive(Debug, Serialize)]
pub struct DimensionPair {
    pub classes: usize,
    pub rules: DimensionSummary,
    pub model: DimensionSummary,
}
#[derive(Debug, Serialize)]
pub struct DimensionSummary {
    pub accuracy: f64,
    pub macro_f1: f64,
    pub unresolved: usize,
}
#[derive(Debug, Serialize)]
pub struct HalfReport {
    pub sessions: usize,
    pub admission_records: usize,
    pub subject: DimensionPair,
    pub project: DimensionPair,
    pub substantive: DimensionPair,
    pub session_mean_macro_f1_rules: f64,
    pub session_mean_macro_f1_model: f64,
    pub exact_triple_rules: f64,
    pub exact_triple_model: f64,
    /// Diagnostic only: subject macro-F1 over the model job's full class list.
    pub subject_macro_f1_full_universe_rules: Option<f64>,
    pub subject_macro_f1_full_universe_model: Option<f64>,
    pub admission_minority_support: usize,
    pub admission_minority_f1_rules: Option<f64>,
    pub admission_minority_f1_model: Option<f64>,
    pub admission_accuracy_rules: f64,
    pub admission_accuracy_model: f64,
}
#[derive(Debug, Serialize)]
pub struct Report {
    pub schema: String,
    pub labels_sha256: String,
    pub rules_sha256: String,
    pub model_sha256: String,
    pub records: usize,
    pub admission_minority_class: String,
    pub admission_minority_count_all: usize,
    pub admission_majority_count_all: usize,
    pub development: HalfReport,
    pub held_out: HalfReport,
    pub session_gain_held_out: f64,
    pub admission_gain_held_out: Option<f64>,
    /// The ≥ 0.10 label floor only; downstream gain and violations are the chair's.
    pub session_label_floor_met: bool,
    pub admission_label_floor_met: bool,
}

fn read_hashed<T: serde::de::DeserializeOwned>((path, expected): (&Path, &str)) -> Result<T> {
    let bytes = fs::read(path).at(path)?;
    if hash(&bytes) != expected {
        return Err(failed("input_hash_mismatch"));
    }
    serde_json::from_slice(&bytes).map_err(|_| failed("json_schema_invalid"))
}
fn kind_key(kind: LabelKind) -> &'static str {
    kind_name(kind)
}
fn summary(s: &DimensionScore) -> DimensionSummary {
    DimensionSummary {
        accuracy: s.accuracy,
        macro_f1: s.macro_f1,
        unresolved: s.unresolved,
    }
}
/// Union of classes seen in truth, rules and model; identical for both systems.
fn universe(t: &[LabellerExport], r: &[PredictionExport], m: &[PredictionExport]) -> Vec<String> {
    t.iter()
        .map(|x| &x.label.selected)
        .chain(r.iter().chain(m).map(|x| &x.label.selected))
        .filter_map(class)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}
type Rows = (
    Vec<LabellerExport>,
    Vec<PredictionExport>,
    Vec<PredictionExport>,
);
fn pair(rows: &Rows) -> Result<(DimensionPair, DimensionScore, DimensionScore)> {
    let classes = universe(&rows.0, &rows.1, &rows.2);
    let r = score(&rows.0, &rows.1, &classes)?;
    let m = score(&rows.0, &rows.2, &classes)?;
    Ok((
        DimensionPair {
            classes: classes.len(),
            rules: summary(&r),
            model: summary(&m),
        },
        r,
        m,
    ))
}
fn correct(t: &LabellerExport, p: &PredictionExport) -> bool {
    p.failure.is_none()
        && class(&t.label.selected).is_some()
        && t.label.selected == p.label.selected
}

fn half(
    rows: &BTreeMap<&'static str, Rows>,
    minority: &str,
    full_subject: &[String],
) -> Result<HalfReport> {
    let get = |k: &str| rows.get(k).ok_or_else(invalid);
    let (subject, ..) = pair(get("subject")?)?;
    let (project, ..) = pair(get("project")?)?;
    let (substantive, ..) = pair(get("substantive")?)?;
    // Exact triple: every session dimension right for the same source.
    let mut triple: BTreeMap<&str, [(bool, bool); 3]> = BTreeMap::new();
    for (n, k) in ["subject", "project", "substantive"].iter().enumerate() {
        let (t, r, m) = get(k)?;
        for ((t, r), m) in t.iter().zip(r).zip(m) {
            triple
                .entry(t.label.source.id.as_str())
                .or_insert([(false, false); 3])[n] = (correct(t, r), correct(t, m));
        }
    }
    let sessions = triple.len();
    if sessions == 0 || get("subject")?.0.len() != sessions {
        return Err(invalid());
    }
    let share = |f: fn(&(bool, bool)) -> bool| {
        triple.values().filter(|v| v.iter().all(f)).count() as f64 / sessions as f64
    };
    let s = get("subject")?;
    let full = |p: &[PredictionExport]| score(&s.0, p, full_subject).ok().map(|x| x.macro_f1);
    let a = get("admission_recommendation")?;
    let binary = [
        candidate_id(LabelKind::AdmissionRecommendation, "embed"),
        candidate_id(LabelKind::AdmissionRecommendation, "skip"),
    ];
    let (ar, am) = (score(&a.0, &a.1, &binary)?, score(&a.0, &a.2, &binary)?);
    let support = ar.support.get(minority).copied().unwrap_or(0);
    let minority_f1 = |x: &DimensionScore| (support > 0).then(|| x.per_class_f1[minority]);
    Ok(HalfReport {
        sessions,
        admission_records: a.0.len(),
        session_mean_macro_f1_rules: (subject.rules.macro_f1
            + project.rules.macro_f1
            + substantive.rules.macro_f1)
            / 3.0,
        session_mean_macro_f1_model: (subject.model.macro_f1
            + project.model.macro_f1
            + substantive.model.macro_f1)
            / 3.0,
        subject,
        project,
        substantive,
        exact_triple_rules: share(|v| v.0),
        exact_triple_model: share(|v| v.1),
        subject_macro_f1_full_universe_rules: full(&s.1),
        subject_macro_f1_full_universe_model: full(&s.2),
        admission_minority_support: support,
        admission_minority_f1_rules: minority_f1(&ar),
        admission_minority_f1_model: minority_f1(&am),
        admission_accuracy_rules: ar.accuracy,
        admission_accuracy_model: am.accuracy,
    })
}

/// Align truth, rules and model on (source, kind, locator); refuse any gap or mismatch.
pub fn compare(i: &Inputs, full_subject_classes: &[String]) -> Result<Report> {
    let truth: Vec<LabellerExport> = read_hashed(i.labels)?;
    let rules: Vec<PredictionExport> = read_hashed(i.rules)?;
    let model: Vec<PredictionExport> = read_hashed(i.model)?;
    let split: Vec<Value> = read_json(i.split)?;
    let sessions: Vec<Value> = read_json(i.sessions)?;
    let listed: Vec<Value> = read_json(i.listed)?;
    let halves: BTreeMap<&str, &str> = split
        .iter()
        .filter_map(|s| Some((s["id"].as_str()?, s["split"].as_str()?)))
        .collect();
    let mut owner = BTreeMap::new();
    for s in &sessions {
        let id = s["locator"]["session_id"].as_str().ok_or_else(invalid)?;
        owner.insert(id.to_string(), s["id"].as_str().ok_or_else(invalid)?);
    }
    for l in &listed {
        let path = l["locator"]["path"].as_str().ok_or_else(invalid)?;
        owner.insert(
            format!("admitted:{path}"),
            l["id"].as_str().ok_or_else(invalid)?,
        );
    }
    type Key = (String, &'static str, String);
    let key = |source: &str, kind, locator: &str| -> Key {
        (source.to_string(), kind_key(kind), locator.to_string())
    };
    let index = |p: &[PredictionExport]| -> Result<BTreeMap<Key, PredictionExport>> {
        let mut out = BTreeMap::new();
        for x in p {
            let k = key(&x.label.source.id, x.label.kind, &x.locator);
            if out.insert(k, x.clone()).is_some() {
                return Err(failed("prediction_duplicate"));
            }
        }
        Ok(out)
    };
    let (mut r, mut m) = (index(&rules)?, index(&model)?);
    if truth.len() != rules.len() || truth.len() != model.len() {
        return Err(failed("prediction_count_mismatch"));
    }
    let mut rows: BTreeMap<&str, BTreeMap<&'static str, Rows>> = BTreeMap::new();
    for t in &truth {
        let k = key(&t.label.source.id, t.label.kind, &t.locator);
        let (pr, pm) = (
            r.remove(&k).ok_or_else(|| failed("prediction_missing"))?,
            m.remove(&k).ok_or_else(|| failed("prediction_missing"))?,
        );
        let pool = owner
            .get(&t.label.source.id)
            .ok_or_else(|| failed("pool_item_missing"))?;
        let h = match halves.get(pool) {
            Some(&"development") => "development",
            Some(&"held_out") => "held_out",
            _ => return Err(failed("split_missing")),
        };
        let e = rows
            .entry(h)
            .or_default()
            .entry(kind_key(t.label.kind))
            .or_default();
        e.0.push(t.clone());
        e.1.push(pr);
        e.2.push(pm);
    }
    let admission: Vec<_> = truth
        .iter()
        .filter(|t| t.label.kind == LabelKind::AdmissionRecommendation)
        .cloned()
        .collect();
    let minority = minority_class(&admission)?;
    let minority_count = admission
        .iter()
        .filter(|t| t.label.selected == Selection::Candidate(minority.clone()))
        .count();
    let get = |h: &str| rows.get(h).ok_or_else(|| failed("split_missing"));
    let development = half(get("development")?, &minority, full_subject_classes)?;
    let held_out = half(get("held_out")?, &minority, full_subject_classes)?;
    let session_gain = held_out.session_mean_macro_f1_model - held_out.session_mean_macro_f1_rules;
    let admission_gain = held_out
        .admission_minority_f1_model
        .zip(held_out.admission_minority_f1_rules)
        .map(|(m, r)| m - r);
    Ok(Report {
        schema: "lorengine.checkpoint-comparison/v1".into(),
        labels_sha256: i.labels.1.into(),
        rules_sha256: i.rules.1.into(),
        model_sha256: i.model.1.into(),
        records: truth.len(),
        admission_minority_count_all: minority_count,
        admission_majority_count_all: admission.len() - minority_count,
        admission_minority_class: if minority
            == candidate_id(LabelKind::AdmissionRecommendation, "embed")
        {
            "embed".into()
        } else {
            "skip".into()
        },
        session_label_floor_met: session_gain + 1e-12 >= 0.10,
        admission_label_floor_met: admission_gain.is_some_and(|g| g + 1e-12 >= 0.10),
        session_gain_held_out: session_gain,
        admission_gain_held_out: admission_gain,
        development,
        held_out,
    })
}
#[cfg(test)]
mod tests;
