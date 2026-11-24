use super::*;
use tempfile::TempDir;
struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    pools: PathBuf,
    validation: PathBuf,
    private: PathBuf,
}
fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let pools = root.join("pools");
    let private = root.join("private");
    fs::create_dir(&pools).unwrap();
    fs::create_dir(&private).unwrap();
    let native = root.join("native");
    fs::create_dir(&native).unwrap();
    let source = native.join("synthetic.jsonl");
    // Only native operator text is included; the system/tool/assistant fixtures are negative controls.
    let lines = [
        serde_json::json!({"sessionId":"synthetic","uuid":"one","message":{"role":"user","content":"Fix Lorengine indexing.\nSynthetic sentence α."}}),
        serde_json::json!({"sessionId":"synthetic","uuid":"two","message":{"role":"assistant","content":"UNWANTED_ASSISTANT_TEXT"}}),
        serde_json::json!({"sessionId":"synthetic","uuid":"three","message":{"role":"user","content":"Test Lorengine rules.\napi_key=sk-synthetic-secret"}}),
    ];
    fs::write(
        &source,
        lines
            .iter()
            .map(|v| format!("{}\n", serde_json::to_string(v).unwrap()))
            .collect::<String>(),
    )
    .unwrap();
    fs::write(
        root.join("report.md"),
        "# Synthetic report\nFix Lorengine.\n",
    )
    .unwrap();
    // Excluded locator is deliberately absent; extract must skip it before opening.
    let sessions = serde_json::json!([{"id":"S-one","locator":{"session_id":"claude:synthetic","path":source,"turn_start":1,"turn_end":2}}]);
    let files = serde_json::json!([{"id":"A-one","locator":{"path":"report.md"}},{"id":"A-excluded","locator":{"path":"missing.log"}}]);
    fs::write(
        pools.join("sessions.json"),
        serde_json::to_vec(&sessions).unwrap(),
    )
    .unwrap();
    fs::write(
        pools.join("listed-records.json"),
        serde_json::to_vec(&files).unwrap(),
    )
    .unwrap();
    fs::write(pools.join("known-projects.json"), b"[\"Lorengine\"]").unwrap();
    fs::write(pools.join("SPLIT.json"), b"[]").unwrap();
    let validation = root.join("validation.json");
    let v = serde_json::json!({"input_sha256":hash(&fs::read(pools.join("listed-records.json")).unwrap()),"records":[{"id":"A-one","locator":{"path":"report.md"},"eligibility":"list-only"},{"id":"A-excluded","locator":{"path":"missing.log"},"eligibility":"excluded"}]});
    fs::write(&validation, serde_json::to_vec(&v).unwrap()).unwrap();
    let hashes: BTreeMap<_, _> = [
        "sessions.json",
        "listed-records.json",
        "known-projects.json",
        "SPLIT.json",
    ]
    .into_iter()
    .map(|n| (n, hash(&fs::read(pools.join(n)).unwrap())))
    .collect();
    fs::write(pools.join("POOL_FREEZE.json"),serde_json::to_vec(&serde_json::json!({"hashes":hashes,"policy_validation":{"sha256":hash(&fs::read(&validation).unwrap())}})).unwrap()).unwrap();
    Fixture {
        _temp: temp,
        root,
        pools,
        validation,
        private,
    }
}

fn human(f: &Fixture, out: &Path) -> Value {
    let receipt: Receipt = read_json(&out.join("EXTRACT_RECEIPT.json")).unwrap();
    let b = load(&out.join("extraction.json"), &receipt.sha256, false).unwrap();
    let span = &b.items[0].spans[0];
    serde_json::json!({"labeller_id":"synthetic-independent","sessions":[{"id":"S-one","subject":{"candidates":[{"value":span.text,"locator":span.locator}],"selected":{"value":span.text}},"project":{"selected":{"value":"Lorengine"}},"substantive":{"selected":{"value":"substantive"}}}],"files":[{"id":"A-one","selected":{"value":"embed"}}],"_fixture_unused":f.root})
}
fn write_human(f: &Fixture, out: &Path) -> PathBuf {
    let mut value = human(f, out);
    value.as_object_mut().unwrap().remove("_fixture_unused");
    let p = f.private.join("human.json");
    fs::write(&p, serde_json::to_vec(&value).unwrap()).unwrap();
    p
}
#[test]
fn extract_assemble_and_inference_share_exact_identity_rendering_and_no_text_export() {
    let f = fixture();
    let out = f.private.join("extracted");
    let receipt = extract(&f.pools, &f.validation, &f.root, &f.private, &out).unwrap();
    assert_eq!(receipt.items, 2);
    assert_eq!(receipt.packets, 0);
    let b = load(&out.join("extraction.json"), &receipt.sha256, false).unwrap();
    assert_eq!(b.excluded_ids, vec!["A-excluded"]);
    assert!(b.items[0].rendered.contains("Fix Lorengine indexing"));
    assert!(!b.items[0].rendered.contains("UNWANTED_ASSISTANT_TEXT"));
    assert!(!b.items[0].rendered.contains("sk-synthetic-secret"));
    assert!(b.items[0].rendered.contains("Synthetic sentence α"));
    assert_eq!(b.items[0].rendered, render(&b.items[0].spans));
    assert!(b.items[0]
        .rendered
        .lines()
        .all(|line| line.starts_with('[')));
    assert_eq!(
        b.items[0].source_sha256,
        source_fingerprint(&PathBuf::from(&b.items[0].path))
            .unwrap()
            .1
    );
    assert!(out.join("spans/S-one.txt").exists());
    assert!(out.join("identity.json").exists());
    let choices = write_human(&f, &out);
    // Live bytes can change: neither assembly nor inference reopens them.
    fs::write(&b.items[0].path, "changed live bytes").unwrap();
    let exported = f.root.join("labels");
    let assembled = assemble(&f.pools, &out, &choices, &exported).unwrap();
    assert_eq!(assembled.packets, 4);
    let frozen = load_bundle(
        &out.join("bundle.json"),
        assembled.bundle_sha256.as_ref().unwrap(),
    )
    .unwrap();
    assert_eq!(frozen.items[0].source, b.items[0].source);
    assert_eq!(frozen.items[0].rendered, b.items[0].rendered);
    let predictions = frozen_rules(&frozen).unwrap();
    let labels: Vec<LabellerExport> = read_json(&exported.join("labels.json")).unwrap();
    for (label, prediction) in labels.iter().zip(predictions) {
        assert_eq!(label.label.source, prediction.label.source);
        assert_eq!(
            label.label.candidate_packet_sha256,
            prediction.label.candidate_packet_sha256
        );
        assert_eq!(label.locator, prediction.locator);
    }
    let text = fs::read_to_string(exported.join("labels.json")).unwrap();
    assert!(!text.contains("Fix Lorengine indexing"));
    assert!(!text.contains("candidates"));
    assert!(exported.join("FREEZE.json").exists());
    assert!(load_bundle(&out.join("bundle.json"), "bad-hash").is_err());
    assert!(assemble(&f.pools, &out, &choices, &exported).is_err());
}
#[test]
fn changed_pool_wrong_privacy_path_or_incomplete_labels_fail_closed() {
    let f = fixture();
    assert!(extract(
        &f.pools,
        &f.validation,
        &f.root,
        &f.private,
        &f.root.join("public")
    )
    .is_err());
    let out = f.private.join("input");
    extract(&f.pools, &f.validation, &f.root, &f.private, &out).unwrap();
    let choices = f.private.join("choices.json");
    fs::write(&choices, b"{}").unwrap();
    let dest = f.root.join("labels");
    assert!(assemble(&f.pools, &out, &choices, &dest).is_err());
    assert!(!dest.exists());
    fs::write(f.pools.join("sessions.json"), b"[]").unwrap();
    assert!(extract(
        &f.pools,
        &f.validation,
        &f.root,
        &f.private,
        &f.private.join("changed")
    )
    .is_err());
}
#[test]
fn invented_subject_unknown_project_duplicate_ids_and_edited_spans_are_rejected() {
    let f = fixture();
    let out = f.private.join("input");
    extract(&f.pools, &f.validation, &f.root, &f.private, &out).unwrap();
    let choices = write_human(&f, &out);
    let good: Value = read_json(&choices).unwrap();
    let dest = f.root.join("labels");
    for case in 0..4 {
        let mut bad = good.clone();
        match case {
            0 => {
                bad["sessions"][0]["subject"]["candidates"][0]["value"] =
                    Value::String("not a literal source substring".into())
            }
            1 => {
                bad["sessions"][0]["project"]["selected"]["value"] =
                    Value::String("not-known".into())
            }
            2 => {
                let duplicate = bad["sessions"][0].clone();
                bad["sessions"].as_array_mut().unwrap().push(duplicate);
            }
            _ => bad["files"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({"id":"A-excluded","selected":{"value":"embed"}})),
        }
        fs::write(&choices, serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(assemble(&f.pools, &out, &choices, &dest).is_err());
        assert!(!dest.exists());
    }
    fs::write(&choices, serde_json::to_vec(&good).unwrap()).unwrap();
    fs::write(out.join("spans/S-one.txt"), "edited").unwrap();
    assert!(assemble(&f.pools, &out, &choices, &dest).is_err());
    assert!(!dest.exists());
}

#[test]
fn validation_hash_check_has_safe_name_and_precedes_all_private_writes() {
    let f = fixture();
    let mut bytes = fs::read(&f.validation).unwrap();
    bytes.push(b'\n');
    fs::write(&f.validation, bytes).unwrap();
    let out = f.private.join("must-not-exist");
    let error = extract(&f.pools, &f.validation, &f.root, &f.private, &out)
        .err()
        .expect("changed validation is rejected");
    assert_eq!(error_code(&error), "validation_hash_mismatch");
    assert!(!out.exists());
    assert_eq!(
        error_code(&Error::InvalidInput("SYNTHETIC_PRIVATE_SOURCE_TEXT".into())),
        "invalid_input"
    );
    let mut freeze: Value = read_json(&f.pools.join("POOL_FREEZE.json")).unwrap();
    freeze["hashes"]["sessions.json"] = Value::String("wrong".into());
    fs::write(
        f.pools.join("POOL_FREEZE.json"),
        serde_json::to_vec(&freeze).unwrap(),
    )
    .unwrap();
    let error = extract(&f.pools, &f.validation, &f.root, &f.private, &out)
        .err()
        .expect("changed pool is rejected");
    assert_eq!(error_code(&error), "pool_hash_mismatch");
    assert!(!out.exists());
}

fn synthetic_session_row(f: &Fixture) -> PoolRow {
    let rows: Vec<PoolRow> = read_json(&f.pools.join("sessions.json")).unwrap();
    rows.into_iter().next().unwrap()
}
fn write_codex(path: &Path, id_field: &str, large_event: bool) {
    let mut meta = serde_json::json!({"type":"session_meta","payload":{}});
    meta["payload"][id_field] = Value::String("synthetic".into());
    let mut rows = vec![
        meta,
        serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Synthetic first turn."}]}}),
        serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user","content":"Synthetic second turn."}}),
    ];
    if large_event {
        rows.push(serde_json::json!({"type":"event_msg","payload":{"type":"agent_message","message":"x".repeat(2*1024*1024)}}));
    }
    fs::write(
        path,
        rows.iter()
            .map(|v| format!("{}\n", serde_json::to_string(v).unwrap()))
            .collect::<String>(),
    )
    .unwrap();
}
#[test]
fn oversized_codex_event_metadata_does_not_discard_valid_operator_turns() {
    let f = fixture();
    let mut row = synthetic_session_row(&f);
    row.locator["session_id"] = Value::String("codex:synthetic".into());
    let path = PathBuf::from(row.locator["path"].as_str().unwrap());
    write_codex(&path, "id", true);
    let item = read_item(&row, true, &f.root, &mut |_| {}).unwrap();
    assert!(item.rendered.contains("Synthetic first turn."));
    assert!(item.rendered.contains("Synthetic second turn."));
    assert!(!item.rendered.contains(&"x".repeat(100)));
    assert_eq!(
        item.source.generation,
        format!("sha256:{}", source_fingerprint(&path).unwrap().1)
    );
    write_codex(&path, "session_id", false);
    let alternate = read_item(&row, true, &f.root, &mut |_| {}).unwrap();
    assert!(alternate.rendered.contains("Synthetic first turn."));
}
#[test]
fn malformed_record_unavailable_turn_and_event_only_layout_are_refused_explicitly() {
    let f = fixture();
    let mut row = synthetic_session_row(&f);
    let path = PathBuf::from(row.locator["path"].as_str().unwrap());
    row.locator["turn_end"] = Value::from(3);
    let e = read_item(&row, true, &f.root, &mut |_| {}).err().unwrap();
    assert_eq!(error_code(&e), "native_turn_range_unavailable");
    row.locator["turn_end"] = Value::from(2);
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(b"{broken JSON\n").unwrap();
    drop(file);
    let e = read_item(&row, true, &f.root, &mut |_| {}).err().unwrap();
    assert_eq!(error_code(&e), "native_json_invalid");
    row.locator["session_id"] = Value::String("codex:synthetic".into());
    fs::write(&path,b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"synthetic\"}}\n").unwrap();
    let e = read_item(&row, true, &f.root, &mut |_| {}).err().unwrap();
    assert_eq!(error_code(&e), "native_layout_unsupported");
}
#[test]
fn append_after_generation_capture_is_refused_without_taking_newer_bytes() {
    let f = fixture();
    let row = synthetic_session_row(&f);
    let e=read_item(&row,true,&f.root,&mut |path| {
        let mut file=OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(b"{\"sessionId\":\"synthetic\",\"uuid\":\"appended\",\"message\":{\"role\":\"user\",\"content\":\"Synthetic newer turn.\"}}\n").unwrap();
    }).err().unwrap();
    assert_eq!(error_code(&e), "source_changed_during_extract");
    assert_eq!(fs::read_dir(&f.private).unwrap().count(), 0);
}
#[test]
fn all_failed_pool_ids_are_reported_and_no_output_is_created() {
    let f = fixture();
    let row = synthetic_session_row(&f);
    let path = PathBuf::from(row.locator["path"].as_str().unwrap());
    fs::write(&path,format!("{}\n",serde_json::json!({"sessionId":"synthetic","uuid":"large-user","message":{"role":"user","content":"x".repeat(2*1024*1024)}}))).unwrap();
    fs::remove_file(f.root.join("report.md")).unwrap();
    let out = f.private.join("must-not-exist");
    let mut failures = Vec::new();
    let error = extract_with_report(&f.pools, &f.validation, &f.root, &f.private, &out, |f| {
        failures.push(f)
    })
    .err()
    .unwrap();
    assert_eq!(error_code(&error), "extract_items_failed");
    assert_eq!(failures.len(), 2);
    assert_eq!(failures[0].id, "S-one");
    assert_eq!(failures[0].class, "native_operator_line_budget");
    assert_eq!(failures[1].id, "A-one");
    assert_eq!(failures[1].class, "file_not_found");
    assert!(!out.exists());
    assert_eq!(fs::read_dir(&f.private).unwrap().count(), 0);
}

#[test]
fn rule_prediction_freeze_uses_only_frozen_bundle_and_never_labels_or_live_sources() {
    let f = fixture();
    let private = f.private.join("input");
    extract(&f.pools, &f.validation, &f.root, &f.private, &private).unwrap();
    let input = write_human(&f, &private);
    let labels = f.root.join("labels");
    let assembled = assemble(&f.pools, &private, &input, &labels).unwrap();
    let bundle_hash = assembled.bundle_sha256.unwrap();
    fs::remove_dir_all(&labels).unwrap();
    fs::remove_file(&input).unwrap();
    let row = synthetic_session_row(&f);
    fs::remove_file(row.locator["path"].as_str().unwrap()).unwrap();
    fs::remove_file(f.root.join("report.md")).unwrap();
    fs::remove_file(private.join("packets.json")).unwrap();
    let out = f.root.join("rules");
    let receipt = freeze_rules(&private.join("bundle.json"), &bundle_hash, 4, &out).unwrap();
    assert_eq!(receipt.records, 4);
    assert_eq!(receipt.bundle_sha256, bundle_hash);
    assert_eq!(receipt.rule_version, RULE_VERSION);
    let bytes = fs::read(out.join("predictions.json")).unwrap();
    assert_eq!(hash(&bytes), receipt.predictions_sha256);
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(!text.contains("Fix Lorengine indexing"));
    assert!(!text.contains("candidates"));
    let frozen: RulesReceipt = read_json(&out.join("FREEZE.json")).unwrap();
    assert_eq!(frozen.predictions_sha256, receipt.predictions_sha256);
    assert!(freeze_rules(&private.join("bundle.json"), &bundle_hash, 4, &out).is_err());
    let bad = f.root.join("wrong-count");
    let e = freeze_rules(&private.join("bundle.json"), &bundle_hash, 5, &bad)
        .err()
        .unwrap();
    assert_eq!(error_code(&e), "prediction_count_mismatch");
    assert!(!bad.exists());
    let bad = f.root.join("wrong-hash");
    let e = freeze_rules(&private.join("bundle.json"), "wrong", 4, &bad)
        .err()
        .unwrap();
    assert_eq!(error_code(&e), "bundle_hash_mismatch");
    assert!(!bad.exists());
}
