use super::*;
fn packet(kind: LabelKind, values: &[&str]) -> ChoicePacket {
    ChoicePacket {
        schema: SCHEMA,
        source: SourceIdentity {
            id: "synthetic-session".into(),
            generation: "sha256:source-one".into(),
        },
        kind,
        candidates: values
            .iter()
            .map(|v| CandidateLabel {
                id: candidate_id(kind, v),
                value: (*v).into(),
                locator: "synthetic:turn:2".into(),
            })
            .collect(),
        locator: "synthetic:turn:1-4".into(),
    }
}
#[test]
fn private_contract_roundtrip_and_text_free_exports() {
    let p = packet(
        LabelKind::Subject,
        &["SYNTHETIC_PRIVATE_SENTENCE", "Lorengine"],
    );
    let r = p
        .record(
            Selection::Candidate(p.candidates[0].id.clone()),
            Producer::Model("kev-pinned-test".into()),
        )
        .unwrap();
    let r: LabelRecord = serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
    assert!(r.selected(&p.source, p.kind, &p.candidates, None).is_none());
    let export = export_prediction(&p, &r).unwrap();
    let bytes = serde_json::to_string(&export).unwrap();
    assert!(!bytes.contains("SYNTHETIC_PRIVATE_SENTENCE"));
    assert!(!bytes.contains("candidates"));
    let label = export_labeller(&p, r.selected.clone(), "independent-synthetic").unwrap();
    assert_eq!(
        serde_json::from_str::<LabellerExport>(&serde_json::to_string(&label).unwrap()).unwrap(),
        label
    );
}
#[test]
fn forged_stale_and_duplicate_choices_are_rejected_without_echo() {
    let p = packet(LabelKind::Subject, &["synthetic secret"]);
    let mut r = rule(&p, "synthetic secret", "", 0).unwrap();
    r.source.generation = "stale".into();
    assert!(export_prediction(&p, &r).is_err());
    assert!(p
        .record(
            Selection::Candidate("invented".into()),
            Producer::Rule("r".into())
        )
        .is_err());
    let mut bad = p.clone();
    bad.candidates.push(bad.candidates[0].clone());
    assert!(bad.validate().is_err());
    bad = p.clone();
    bad.candidates[0].id = "synthetic secret".into();
    assert!(!bad
        .validate()
        .unwrap_err()
        .to_string()
        .contains("synthetic secret"));
    assert_eq!(candidate_id(p.kind, " A   B "), candidate_id(p.kind, "a b"));
}
#[test]
fn rules_use_matching_candidates_and_abstain_without_invention() {
    let p = packet(LabelKind::Subject, &["alpha", "beta"]);
    assert_eq!(
        rule(&p, "alpha beta beta", "", 0).unwrap().selected,
        Selection::Candidate(p.candidates[1].id.clone())
    );
    assert_eq!(
        rule(&p, "alphabet", "", 0).unwrap().selected,
        Selection::Unknown
    );
    let p = packet(LabelKind::Substantive, &["substantive", "chatter"]);
    assert_eq!(
        rule(&p, "fix the tool and test", "", 0).unwrap().selected,
        Selection::Candidate(p.candidates[0].id.clone())
    );
    assert_eq!(
        rule(&p, "hello", "", 0).unwrap().selected,
        Selection::Candidate(p.candidates[1].id.clone())
    );
    let p = packet(LabelKind::AdmissionRecommendation, &["embed", "skip"]);
    assert_eq!(
        rule(&p, "synthetic", "reports/a.md", 20).unwrap().selected,
        Selection::Candidate(p.candidates[1].id.clone())
    );
    assert_eq!(
        rule(&p, "synthetic", "src/a.rs", 20).unwrap().selected,
        Selection::Candidate(p.candidates[0].id.clone())
    );
}
#[test]
fn scores_missing_abstaining_failed_and_unresolved_conservatively() {
    let p = packet(LabelKind::Subject, &["alpha"]);
    let t = export_labeller(
        &p,
        Selection::Candidate(p.candidates[0].id.clone()),
        "blind-synthetic",
    )
    .unwrap();
    let mut pred = export_prediction(&p, &rule(&p, "alpha", "", 0).unwrap()).unwrap();
    let universe = vec![p.candidates[0].id.clone()];
    assert_eq!(
        score(
            std::slice::from_ref(&t),
            std::slice::from_ref(&pred),
            &universe
        )
        .unwrap()
        .macro_f1,
        1.0
    );
    pred.failure = Some(Failure::Timeout);
    assert_eq!(
        score(
            std::slice::from_ref(&t),
            std::slice::from_ref(&pred),
            &universe
        )
        .unwrap()
        .macro_f1,
        0.0
    );
    assert!(score(std::slice::from_ref(&t), &[], &universe).is_err());
    pred.failure = None;
    pred.label.source.generation = "stale".into();
    assert!(score(
        std::slice::from_ref(&t),
        std::slice::from_ref(&pred),
        &universe
    )
    .is_err());
    let t = export_labeller(&p, Selection::Abstain, "blind-synthetic").unwrap();
    let pred = export_prediction(
        &p,
        &p.record(Selection::Abstain, Producer::Rule("r".into()))
            .unwrap(),
    )
    .unwrap();
    let s = score(&[t], &[pred], &[p.candidates[0].id.clone()]).unwrap();
    assert_eq!(s.accuracy, 0.0);
    assert_eq!(s.macro_f1, 0.0);
    assert_eq!(s.unresolved, 1);
}
#[test]
fn minority_and_admission_floor_are_not_the_historical_one_point_margin() {
    let p = packet(LabelKind::AdmissionRecommendation, &["embed", "skip"]);
    let a = export_labeller(
        &p,
        Selection::Candidate(p.candidates[0].id.clone()),
        "blind",
    )
    .unwrap();
    let b = export_labeller(
        &p,
        Selection::Candidate(p.candidates[1].id.clone()),
        "blind",
    )
    .unwrap();
    assert_eq!(minority_class(&[a.clone(), b]).unwrap(), p.candidates[0].id);
    assert!(minority_class(&[a]).is_err());
    assert!(passes_bar(0.6, 0.7, 0.01, 0, 0, 0));
    assert!(!passes_bar(0.6, 0.69, 0.01, 0, 0, 0));
    assert!(!passes_bar(0.6, 0.8, 0.0, 0, 0, 0));
    assert!(!passes_bar(0.6, 0.8, 0.1, 1, 0, 0));
    assert!(!passes_bar(0.6, 0.8, 0.1, 0, 1, 0));
    assert!(!passes_bar(0.6, 0.8, 0.1, 0, 0, 1));
    assert!(!passes_bar(0.6, f64::NAN, 0.1, 0, 0, 0));
}
