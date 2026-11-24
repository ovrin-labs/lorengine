use super::*;
use tempfile::TempDir;
fn packet(source: &str, kind: LabelKind, values: &[&str]) -> ChoicePacket {
    ChoicePacket {
        schema: SCHEMA,
        source: SourceIdentity {
            id: source.into(),
            generation: "sha256:synthetic".into(),
        },
        kind,
        candidates: values
            .iter()
            .map(|v| CandidateLabel {
                id: candidate_id(kind, v),
                value: (*v).into(),
                locator: "synthetic:span".into(),
            })
            .collect(),
        locator: format!("{source}#synthetic"),
    }
}
struct Set {
    _temp: TempDir,
    dir: PathBuf,
    hashes: BTreeMap<&'static str, String>,
}
/// Four synthetic sessions and four files, two of each per half. The model is always
/// right; rules miss every subject and every embed.
fn set(drop_model_record: bool) -> Set {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_path_buf();
    let (mut truth, mut rules, mut model) = (vec![], vec![], vec![]);
    let mut push = |p: ChoicePacket, right: &str, rule: &str| {
        let pick = |v: &str| Selection::Candidate(candidate_id(p.kind, v));
        truth.push(export_labeller(&p, pick(right), "synthetic-labeller").unwrap());
        let rec = |v: &str, producer| p.record(pick(v), producer).unwrap();
        rules.push(export_prediction(&p, &rec(rule, Producer::Rule("r".into()))).unwrap());
        model.push(export_prediction(&p, &rec(right, Producer::Model("m".into()))).unwrap());
    };
    let mut sessions = vec![];
    let mut split = vec![];
    for (n, h) in ["development", "development", "held_out", "held_out"]
        .iter()
        .enumerate()
    {
        let source = format!("claude:s{n}");
        push(packet(&source, LabelKind::Subject, &["a", "b"]), "a", "b");
        push(packet(&source, LabelKind::Project, &["p", "q"]), "p", "p");
        push(
            packet(&source, LabelKind::Substantive, &["substantive", "chatter"]),
            "substantive",
            "substantive",
        );
        sessions.push(serde_json::json!({"id":format!("S-{n}"),"locator":{"session_id":source}}));
        split.push(serde_json::json!({"id":format!("S-{n}"),"split":h}));
    }
    let mut listed = vec![];
    for (n, (h, right)) in [
        ("development", "embed"),
        ("development", "skip"),
        ("held_out", "embed"),
        ("held_out", "skip"),
    ]
    .iter()
    .enumerate()
    {
        let path = format!("synthetic/{n}.md");
        let p = packet(
            &format!("admitted:{path}"),
            LabelKind::AdmissionRecommendation,
            &["embed", "skip"],
        );
        push(p, right, "skip");
        listed.push(serde_json::json!({"id":format!("A-{n}"),"locator":{"path":path}}));
        split.push(serde_json::json!({"id":format!("A-{n}"),"split":h}));
    }
    if drop_model_record {
        model.pop();
    }
    let mut hashes = BTreeMap::new();
    for (name, v) in [
        ("labels", serde_json::to_vec(&truth).unwrap()),
        ("rules", serde_json::to_vec(&rules).unwrap()),
        ("model", serde_json::to_vec(&model).unwrap()),
        ("split", serde_json::to_vec(&split).unwrap()),
        ("sessions", serde_json::to_vec(&sessions).unwrap()),
        ("listed", serde_json::to_vec(&listed).unwrap()),
    ] {
        hashes.insert(name, hash(&v));
        fs::write(dir.join(name), v).unwrap();
    }
    Set {
        _temp: temp,
        dir,
        hashes,
    }
}
fn run(s: &Set, labels_hash: &str) -> Result<Report> {
    let (l, r, m) = (
        s.dir.join("labels"),
        s.dir.join("rules"),
        s.dir.join("model"),
    );
    compare(
        &Inputs {
            labels: (&l, labels_hash),
            rules: (&r, &s.hashes["rules"]),
            model: (&m, &s.hashes["model"]),
            split: &s.dir.join("split"),
            sessions: &s.dir.join("sessions"),
            listed: &s.dir.join("listed"),
        },
        &[],
    )
}
#[test]
fn halves_metrics_and_floor_follow_the_frozen_plan() {
    let s = set(false);
    let report = run(&s, &s.hashes["labels"]).unwrap();
    let h = &report.held_out;
    assert_eq!(
        (h.sessions, h.admission_records, report.records),
        (2, 2, 16)
    );
    // One shared universe: the rules' stray class is a zero term for both systems.
    assert_eq!(h.subject.classes, 2);
    assert_eq!(h.subject.model.macro_f1, 0.5);
    assert_eq!(h.subject.model.accuracy, 1.0);
    assert_eq!(h.subject.rules.macro_f1, 0.0);
    assert_eq!(h.exact_triple_model, 1.0);
    assert_eq!(h.exact_triple_rules, 0.0);
    // A tie in the full pool chooses embed; rules never pick it.
    assert_eq!(report.admission_minority_class, "embed");
    assert_eq!(h.admission_minority_support, 1);
    assert_eq!(h.admission_minority_f1_rules, Some(0.0));
    assert_eq!(h.admission_minority_f1_model, Some(1.0));
    assert!(report.session_label_floor_met && report.admission_label_floor_met);
    assert!(h.subject_macro_f1_full_universe_model.is_none());
    let text = serde_json::to_string(&report).unwrap();
    assert!(!text.contains("synthetic/") && !text.contains("claude:s"));
}
#[test]
fn changed_input_or_missing_prediction_refuses() {
    let s = set(false);
    assert_eq!(
        error_code(&run(&s, &"0".repeat(64)).unwrap_err()),
        "input_hash_mismatch"
    );
    let s = set(true);
    assert!(run(&s, &s.hashes["labels"]).is_err());
}
