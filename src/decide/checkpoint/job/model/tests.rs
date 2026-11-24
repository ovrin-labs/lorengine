use super::*;
fn item(id: &str, kind: LabelKind, values: &[&str]) -> FrozenItem {
    let source = SourceIdentity {
        id: format!("synthetic:{id}"),
        generation: "sha256:synthetic".into(),
    };
    let locator = format!("synthetic:{id}:line:1");
    let spans = vec![RenderedSpan {
        locator: locator.clone(),
        turn: None,
        text: "SYNTHETIC_PRIVATE_STATE alpha".into(),
    }];
    let rendered = render(&spans);
    let packet = ChoicePacket {
        schema: SCHEMA,
        source: source.clone(),
        kind,
        candidates: values
            .iter()
            .map(|v| CandidateLabel {
                id: candidate_id(kind, v),
                value: (*v).into(),
                locator: locator.clone(),
            })
            .collect(),
        locator: locator.clone(),
    };
    FrozenItem {
        id: id.into(),
        path: "synthetic.md".into(),
        bytes: 20,
        source_sha256: "synthetic".into(),
        source,
        locator,
        spans,
        rendered_sha256: hash(rendered.as_bytes()),
        rendered,
        packets: vec![packet],
    }
}
fn bundle() -> Bundle {
    Bundle {
        schema: FORMAT.into(),
        input_hashes: BTreeMap::new(),
        excluded_ids: vec![],
        items: vec![
            item("S-one", LabelKind::Subject, &["alpha", "beta"]),
            item(
                "A-one",
                LabelKind::AdmissionRecommendation,
                &["embed", "skip"],
            ),
        ],
    }
}
fn reply(req: &Value) -> Value {
    let mut answers = serde_json::Map::new();
    for (key, q) in req["questions"].as_object().unwrap() {
        let options = q["criteria"].as_object().unwrap();
        let chosen = options.keys().next().unwrap();
        let probs: serde_json::Map<_, _> = options
            .keys()
            .map(|k| (k.clone(), Value::from(if k == chosen { 1.0 } else { 0.0 })))
            .collect();
        answers.insert(key.clone(),serde_json::json!({"type":"choice","choice":chosen,"probabilities":probs,"confidence":1.0}));
    }
    serde_json::json!({"answers":answers,"usage":{"input_tokens":20,"output_tokens":0}})
}
#[test]
fn five_hundred_calls_preserve_first_predictions_and_export_no_source_text() {
    let b = bundle();
    let mut count = 0;
    let r = run(
        &b,
        500,
        Instant::now() + Duration::from_secs(20),
        Duration::from_secs(30),
        |req, _, _| {
            count += 1;
            assert_eq!(req["state"], b.items[(count - 1) % 2].rendered);
            Ok(reply(req))
        },
    )
    .unwrap();
    assert_eq!(count, 500);
    assert_eq!(r.calls.len(), 500);
    assert!(r.calls.iter().all(|c| c.valid && !c.repeat_changed));
    assert_eq!(r.predictions.len(), 2);
    let output = serde_json::to_string(&r.predictions).unwrap();
    assert!(!output.contains("SYNTHETIC_PRIVATE_STATE"));
    for p in &r.predictions {
        assert!(matches!(p.producer, Producer::Model(_)));
    }
}
#[test]
fn timeout_stops_without_retry_and_keeps_complete_abstaining_output() {
    let b = bundle();
    let mut count = 0;
    let r = run(
        &b,
        500,
        Instant::now() + Duration::from_secs(20),
        Duration::from_secs(30),
        |_, _, _| {
            count += 1;
            Err(Failure::Timeout)
        },
    )
    .unwrap();
    assert_eq!(count, 1);
    assert_eq!(r.calls.len(), 1);
    assert_eq!(r.predictions.len(), 2);
    assert_eq!(r.predictions[0].failure, Some(Failure::Timeout));
    assert!(r
        .predictions
        .iter()
        .all(|p| p.label.selected == Selection::Abstain));
    let unavailable = run(
        &b,
        500,
        Instant::now() + Duration::from_secs(20),
        Duration::from_secs(30),
        |_, _, _| Err(Failure::Unavailable),
    )
    .unwrap();
    assert_eq!(unavailable.calls.len(), 1);
    let r = run(
        &b,
        500,
        Instant::now(),
        Duration::from_secs(30),
        |_, _, _| panic!("expired budget must make no request"),
    )
    .unwrap();
    assert!(r.calls.is_empty());
    assert_eq!(r.predictions.len(), 2);
}
#[test]
fn invalid_choices_or_probabilities_are_rejected_without_echo_or_free_text() {
    let b = bundle();
    let req = request(&b.items[0]).unwrap();
    let mut response = reply(&req);
    response["answers"]["subject"]["choice"] = Value::String("SYNTHETIC_PRIVATE_BAD_REPLY".into());
    assert!(matches!(
        decode(&b.items[0], &response),
        Err(Failure::Malformed)
    ));
    let response = serde_json::json!({"answers":{"subject":{"type":"choice","choice":"__other","probabilities":{"__other":1.0},"confidence":1.0}}});
    assert!(matches!(
        decode(&b.items[0], &response),
        Err(Failure::Malformed)
    ));
}
fn counts(b: &Bundle) -> tokens::Counts {
    let items = b
        .items
        .iter()
        .map(|i| tokens::ItemCount {
            item_id: i.id.clone(),
            request_sha256: hash(&serde_json::to_vec(&request(i).unwrap()).unwrap()),
            decision_tokens: i
                .packets
                .iter()
                .map(|p| (kind_name(p.kind).into(), 1200))
                .collect(),
            option_counts: request(i).unwrap()["questions"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, q)| (k.clone(), q["criteria"].as_object().unwrap().len() as u64))
                .collect(),
            questions: i
                .packets
                .iter()
                .map(|p| (kind_name(p.kind).into(), 20000))
                .collect(),
        })
        .collect();
    tokens::Counts {
        schema: "lorengine.token-counts/v2".into(),
        bundle_sha256: "synthetic".into(),
        items,
        max_prompt_tokens: 20000,
        max_request_tokens: 20000,
        max_decision_tokens: 1200,
        total_500_tokens: 10000000,
        context: 98304,
        parallel: 3,
        batch: 2048,
        ubatch: 2048,
        per_call_seconds: 50,
    }
}
#[test]
fn measured_settings_bind_exact_requests_and_reject_drift() {
    let b = bundle();
    let mut c = counts(&b);
    c.validate(&b, "synthetic").unwrap();
    c.items[0].request_sha256 = "wrong".into();
    assert!(c.validate(&b, "synthetic").is_err());
    let mut c = counts(&b);
    c.ubatch = 512;
    assert!(c.validate(&b, "synthetic").is_err());
    let mut c = counts(&b);
    c.per_call_seconds = 10;
    assert!(c.validate(&b, "synthetic").is_err());
}
#[test]
fn synthetic_warmup_has_no_scored_call_and_uses_outer_deadline() {
    let b = bundle();
    let c = counts(&b);
    let mut warmups = 0;
    let q = serde_json::json!({"type":"choice","instructions":" warm","criteria":{"a":"warm","b":"warm"}});
    let req = serde_json::json!({"state":" warm".repeat(20000),"questions":{"subject":q,"project":q,"substantive":q}});
    assert!(warmup(
        Instant::now() + Duration::from_secs(600),
        &req,
        |req, limit| {
            warmups += 1;
            assert!(limit > Duration::from_secs(590));
            Ok(reply(req))
        }
    ));
    let scored = run(
        &b,
        500,
        Instant::now() + Duration::from_secs(600),
        Duration::from_secs(c.per_call_seconds),
        |req, limit, _| {
            assert_eq!(limit, Duration::from_secs(50));
            Ok(reply(req))
        },
    )
    .unwrap();
    assert_eq!(warmups, 1);
    assert_eq!(scored.calls.len(), 500);
    assert!(!warmup(Instant::now(), &req, |_, _| panic!(
        "expired warmup"
    )));
    assert!(!warmup(
        Instant::now() + Duration::from_secs(600),
        &req,
        |_, _| Err(Failure::Timeout)
    ));
    assert!(!warmup(
        Instant::now() + Duration::from_secs(600),
        &req,
        |_, _| Ok(serde_json::json!({}))
    ));
}
#[test]
fn http_errors_export_only_allowlisted_classes() {
    let v = serde_json::json!({"error":{"message":"the question and its options (1266 tokens) are too large to process. increase the batch size (current batch size: 512)","type":"invalid_request_error"}});
    assert_eq!(classify_http_error(&v), "decision_batch_too_small");
    assert_eq!(
        classify_http_error(&serde_json::json!({"error":{"message":"SYNTHETIC_PRIVATE_ERROR"}})),
        "http_error"
    );
    let b = bundle();
    let r = run(
        &b,
        1,
        Instant::now() + Duration::from_secs(60),
        Duration::from_secs(30),
        |_, _, d| {
            d.http_status = Some(400);
            d.error_class = Some("decision_batch_too_small");
            Err(Failure::Unavailable)
        },
    )
    .unwrap();
    assert_eq!(r.calls[0].http_status, Some(400));
    assert_eq!(
        r.calls[0].error_class.as_deref(),
        Some("decision_batch_too_small")
    );
}
#[test]
fn missing_or_failed_cpu_rehearsal_cannot_qualify() {
    let b = bundle();
    let c = counts(&b);
    assert!(rehearsal::validate(
        &b,
        &c,
        &serde_json::json!([]),
        &serde_json::json!({}),
        "hash"
    )
    .is_err());
}

#[test]
fn completed_cpu_rehearsal_binds_shapes_and_refuses_failed_or_changed_receipts() {
    let b = bundle();
    let c = counts(&b);
    let cases:Vec<_>=b.items.iter().enumerate().map(|(n,item)|{
        let mut req=request(item).unwrap();req["state"]=Value::String(" warm".into());
        for q in req["questions"].as_object_mut().unwrap().values_mut(){
            q["instructions"]=Value::String(" warm".into());
            for v in q["criteria"].as_object_mut().unwrap().values_mut(){*v=Value::String("warm".into());}
        }
        let measurements:serde_json::Map<_,_>=c.items[n].questions.iter().map(|(key,tokens)|(key.clone(),serde_json::json!({"tokens":tokens,"decision_tokens":1200,"options":c.items[n].option_counts[key]}))).collect();
        serde_json::json!({"id":format!("index-{}",n+1),"source_index":n,"request":req,"measurements":measurements})
    }).collect();
    let fixtures = Value::from(cases);
    let mut cpu = serde_json::json!({"mode":"cpu","batch":2048,"ubatch":2048,"parallel":3,"context":98304,"owned_server_reaped":true,"fixtures_sha256":"hash","cases":[{"id":"index-1","http_status":200,"error_class":"ok"},{"id":"index-2","http_status":200,"error_class":"ok"}]});
    rehearsal::validate(&b, &c, &fixtures, &cpu, "hash").unwrap();
    cpu["cases"][1]["http_status"] = Value::from(400);
    assert!(rehearsal::validate(&b, &c, &fixtures, &cpu, "hash").is_err());
    cpu["cases"][1]["http_status"] = Value::from(200);
    assert!(rehearsal::validate(&b, &c, &fixtures, &cpu, "different-hash").is_err());
    cpu["owned_server_reaped"] = Value::Bool(false);
    assert!(rehearsal::validate(&b, &c, &fixtures, &cpu, "hash").is_err());
}
