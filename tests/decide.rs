use lorengine::decide::*;
use std::collections::BTreeSet;
fn request() -> TrainingRequest {
    TrainingRequest {
        device: "cpu".into(),
        ledger_id: None,
        seed: 24,
        epochs: 100,
    }
}
fn pool(point: Point, n: usize, evaluation: bool) -> Vec<u8> {
    let mut s = String::new();
    for i in 0..n {
        for (j, label) in point.labels().iter().enumerate() {
            let text = if j == 0 {
                "ordinary implementation source cedar cedar"
            } else {
                "ancillary notes maple maple"
            };
            let path = if point == Point::Admission {
                format!("ambiguous/{i}.blob")
            } else {
                String::new()
            };
            let v = serde_json::json!({"path":path,"first_line_kind":text,"text":text,"screen":text,"label":label,"split_group":format!("{}-{i}-{j}",if evaluation {"eval"}else{"train"})});
            s.push_str(&v.to_string());
            s.push('\n');
        }
    }
    s.into_bytes()
}
#[test]
fn rules_and_receipt() {
    for (point, text, expected) in [
        (Point::Padding, "permission is hereby granted", "padding"),
        (Point::Padding, "fn compute() { return 42; }", "substantive"),
        (Point::TurnState, "old done\nRunning a command", "working"),
        (Point::TurnState, "waiting for seat lock", "waiting_on_job"),
        (Point::TurnState, "choose an option", "asking"),
        (Point::TurnState, "I cannot comply", "refused"),
        (
            Point::TurnState,
            "retry\nretry\nretry\nretry\nretry",
            "looping",
        ),
        (Point::TurnState, "done; going idle", "finished"),
    ] {
        let i = Input::text(point, text);
        assert_eq!(Rule(point).decide(&i).label, expected);
    }
    let mut i = Input::text(Point::Admission, "fn main() {}");
    i.path = "source.rs".into();
    assert_eq!(Rule(Point::Admission).decide(&i).label, "embed");
    i.bytes = 2_000_000;
    assert_eq!(Rule(Point::Admission).decide(&i).label, "list_only");
    let line = receipt_line(&i, &Rule(Point::Admission).decide(&i), 1).unwrap();
    assert!(!line.contains("fn main"));
    assert!(line.contains("input_blake3"));
}
#[test]
fn deterministic_training_and_gpu_permission_only() {
    let raw = pool(Point::Padding, 5, false);
    let r = request();
    let a = train(Point::Padding, &raw, &r, &BTreeSet::new()).unwrap();
    let b = train(Point::Padding, &raw, &r, &BTreeSet::new()).unwrap();
    assert_eq!(a.version(), b.version());
    println!("determinism blake3 {} = {}", a.version(), b.version());
    let mut gpu = r.clone();
    gpu.device = "gpu".into();
    assert!(check_training_request(&gpu, &BTreeSet::new()).is_err());
    println!("GPU no id: refused");
    gpu.ledger_id = Some("fabricated".into());
    assert!(check_training_request(&gpu, &BTreeSet::new()).is_err());
    println!("GPU fabricated id: refused");
    // Test set is injected at the permission seam; campaign proof below reads authoritative IDs.
    gpu.ledger_id = Some("existing-test-entry".into());
    let ids = BTreeSet::from(["existing-test-entry".into()]);
    let record = check_training_request(&gpu, &ids).unwrap();
    assert_eq!(record.ledger_id, gpu.ledger_id);
    assert!(train(Point::Padding, &raw, &gpu, &ids).is_err());
    let d = tempfile::tempdir().unwrap();
    a.save(&d.path().join("candidate.json")).unwrap();
    assert_eq!(
        Candidate::load(&d.path().join("candidate.json"))
            .unwrap()
            .version(),
        a.version()
    );
}
#[test]
fn admission_win_tie_retirement_and_padding_participation() {
    let raw = pool(Point::Padding, 10, false);
    let eval = pool(Point::Padding, 60, true);
    let m = train(Point::Padding, &raw, &request(), &BTreeSet::new()).unwrap();
    let record = admit(&m, &Rule(Point::Padding), &eval).unwrap();
    assert!(
        record.admitted(),
        "{}",
        serde_json::to_string(&record).unwrap()
    );
    assert_eq!(record.bootstrap_resamples, 10_000);
    assert_eq!(record.latency_calls, 1000);
    let overlap = String::from_utf8(eval.clone())
        .unwrap()
        .replace("eval-", "train-");
    let blocked = admit(&m, &Rule(Point::Padding), overlap.as_bytes()).unwrap();
    assert!(!blocked.admitted());
    assert!(blocked
        .reasons
        .iter()
        .any(|r| r == "training group overlap"));
    let mut registry = Registry::default();
    assert!(registry.installed().is_empty());
    let other = train(
        Point::Admission,
        &pool(Point::Admission, 10, false),
        &request(),
        &BTreeSet::new(),
    )
    .unwrap();
    assert!(registry.apply(other, &record).is_err());
    registry.apply(m.clone(), &record).unwrap();
    let input = Input::text(Point::Padding, "ancillary notes maple maple");
    let v = registry.decide(&input);
    assert!(matches!(v.by, By::Model(_)));
    assert_eq!(v.label, "padding");
    let chunk = lorengine::types::Chunk {
        id: "fixture".into(),
        content_hash: "fixture".into(),
        file_path: "context.md".into(),
        corpus: lorengine::types::CorpusKind::Project,
        chunk_type: lorengine::types::ChunkType::Document,
        language: None,
        symbol: None,
        section_headers: vec![],
        content: input.text.clone(),
        line_start: 1,
        line_end: 1,
        modified_at_unix_ms: 0,
        indexed_at_unix_ms: 0,
        session_id: None,
        turn_start: None,
        turn_end: None,
        metadata: Default::default(),
        source_reference: None,
    };
    let (retain, receipt) = registry.padding(&chunk, false).unwrap();
    assert!(!retain);
    assert!(receipt.contains("hashed-logistic-A"));
    println!("retrieval seam receipt {receipt}");
    let mut preserve = input.clone();
    preserve.preserve_padding = true;
    assert_eq!(registry.decide(&preserve).label, "substantive");
    // Same predictions as the rule => candidate cannot retain admission.
    let tie = eval
        .split(|&b| b == b'\n')
        .filter(|s| !s.is_empty())
        .map(|s| {
            let mut v: serde_json::Value = serde_json::from_slice(s).unwrap();
            v["label"] = "substantive".into();
            v.to_string() + "\n"
        })
        .collect::<String>();
    let record = admit(&m, &Rule(Point::Padding), tie.as_bytes()).unwrap();
    assert!(!record.admitted());
    registry.apply(m, &record).unwrap();
    assert!(registry.installed().is_empty());
    assert!(installed().is_empty());
}
#[test]
fn abstention_and_invalid_pool() {
    let raw = pool(Point::Padding, 1, false);
    let mut r = request();
    r.epochs = 1;
    let m = train(Point::Padding, &raw, &r, &BTreeSet::new()).unwrap();
    let v = m.decide(&Input::text(Point::Padding, "unseen"));
    assert_eq!(v.by, By::Rule);
    assert_eq!(v.fallback.as_deref(), Some("below abstention threshold"));
    assert!(read_pool(Point::Padding, b"{\"label\":\"bad\"}").is_err());
    assert!(admit(&m, &Rule(Point::Admission), &raw).is_err());
}

/// Explicit opt-in evidence run: CPU training pools only, no installed state or hidden evaluation.
#[test]
#[ignore]
fn campaign_evidence() {
    let root = std::path::PathBuf::from(std::env::var_os("T24_CAMPAIGN").unwrap());
    let scratch = root.join("work/T24/scratch");
    let mut ids = BTreeSet::new();
    let ledger = std::fs::read_to_string(scratch.join("ledger-ids.txt")).unwrap();
    ids.extend(ledger.lines().map(str::to_owned));
    let mut gpu = request();
    gpu.device = "gpu".into();
    gpu.ledger_id = Some("OD-2026-10-13-04".into());
    println!(
        "authoritative GPU permission-only {}",
        serde_json::to_string(&check_training_request(&gpu, &ids).unwrap()).unwrap()
    );
    for (point, file) in [
        (Point::Admission, "admission"),
        (Point::Padding, "padding"),
        (Point::TurnState, "agent_turns"),
    ] {
        let bytes = std::fs::read(root.join(format!("labels/train/{file}.jsonl"))).unwrap();
        let a = train(point, &bytes, &request(), &ids).unwrap();
        let b = train(point, &bytes, &request(), &ids).unwrap();
        assert_eq!(a.version(), b.version());
        a.save(&scratch.join(format!("{file}-candidate.json")))
            .unwrap();
        println!(
            "{file}: deterministic {} = {}; record {}",
            a.version(),
            b.version(),
            serde_json::to_string(a.training()).unwrap()
        );
        if point == Point::TurnState {
            let pool = read_pool(point, &bytes).unwrap();
            let groups: BTreeSet<_> = pool.iter().map(|e| e.group.clone()).collect();
            let held = groups.iter().next().unwrap();
            let mut train_bytes = String::new();
            let mut held_bytes = String::new();
            for line in std::str::from_utf8(&bytes).unwrap().lines() {
                let v: serde_json::Value = serde_json::from_str(line).unwrap();
                if v["split_group"].as_str() == Some(held) {
                    held_bytes.push_str(line);
                    held_bytes.push('\n');
                } else {
                    train_bytes.push_str(line);
                    train_bytes.push('\n');
                }
            }
            let split = train(point, train_bytes.as_bytes(), &request(), &ids).unwrap();
            split
                .save(&scratch.join("agent_turns-diagnostic-candidate.json"))
                .unwrap();
            let result = admit(&split, &Rule(point), held_bytes.as_bytes()).unwrap();
            assert!(!result.admitted());
            std::fs::write(
                scratch.join("turn-admission.json"),
                serde_json::to_vec_pretty(&result).unwrap(),
            )
            .unwrap();
            println!(
                "turn held-session record {}",
                serde_json::to_string(&result).unwrap()
            );
        }
    }
}
