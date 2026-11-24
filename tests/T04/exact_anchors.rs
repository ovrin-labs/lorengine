use lorengine::{config::Config, engine::Engine, service_state, types::*};
use std::path::PathBuf;
fn workspace() -> PathBuf {
    std::env::var_os("T04_ANCHOR_WORK")
        .map(PathBuf::from)
        .expect("private work path")
}
fn evidence() -> PathBuf {
    std::env::var_os("T04_ANCHOR_EVIDENCE")
        .map(PathBuf::from)
        .expect("private evidence path")
}
fn items(p: &ContextPack) -> Vec<(&str, &str, Option<&SourceReference>)> {
    p.primary_anchors
        .iter()
        .chain(p.authority_anchors.iter())
        .map(|i| {
            (
                i.chunk_id.as_str(),
                i.snippet.content.as_str(),
                i.source_reference.as_ref(),
            )
        })
        .chain(
            p.supporting_evidence
                .iter()
                .chain(p.structural_neighbors.iter())
                .map(|i| {
                    (
                        i.chunk_id.as_str(),
                        i.snippet.content.as_str(),
                        i.source_reference.as_ref(),
                    )
                }),
        )
        .collect()
}
#[test]
fn exact_t08_intent_anchors_and_existing_positives() {
    let work = workspace();
    let fixture = work.join("matched-corpus");
    let root = tempfile::tempdir_in(&work).unwrap();
    for rel in [
        "notes/current_operator_turns.json",
        "notes/08_35_transcript.json",
        "notes/native.jsonl",
        "project/src/config.rs",
        "project/src/types.rs",
        "project/src/protocol.rs",
    ] {
        let dst = root.path().join(rel);
        std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
        assert!(std::process::Command::new("/usr/bin/cp")
            .arg("-p")
            .arg(fixture.join(rel))
            .arg(dst)
            .status()
            .unwrap()
            .success());
    }
    service_state::unlock(root.path()).unwrap();
    let cfg = Config::from_toml(&std::fs::read_to_string(fixture.join("selected.toml")).unwrap())
        .unwrap();
    let voice: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.join("notes/08_35_transcript.json")).unwrap(),
    )
    .unwrap();
    let e = Engine::open(root.path(), cfg).unwrap();
    e.index_path(std::path::Path::new("notes")).unwrap();
    let g = e.index_path(std::path::Path::new("project/src")).unwrap();
    assert_eq!(g.file_count, 6);
    assert_eq!(g.chunk_count, 91);
    let cases = [
        (
            "Which model and reasoning level did the operator select?",
            None,
            Some(321),
        ),
        (
            "What supersedes the historical host-only direction?",
            Some(0),
            None,
        ),
        (
            "What product and delivery form did the operator select for Lorengine?",
            Some(12),
            None,
        ),
        ("Where is RequestType defined?", None, None),
    ];
    let mut measurements = vec![];
    let mut misses = vec![];
    for (query, segment, line) in cases {
        let now = std::time::Instant::now();
        let p = e
            .query(
                query,
                QueryOptions {
                    limit: 10,
                    token_budget: Some(4096),
                    ..Default::default()
                },
            )
            .unwrap();
        let micros = now.elapsed().as_micros();
        let present = items(&p).iter().any(|(_, content, r)| {
            r.is_some_and(|r| {
                if let Some(s) = segment {
                    r.admitted_path == "notes/08_35_transcript.json"
                        && r.locator.segment_id == Some(s)
                        && *content
                            == voice["segments"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .find(|v| v["chunk_id"].as_u64() == Some(s as u64))
                                .unwrap()["text"]
                                .as_str()
                                .unwrap()
                } else if let Some(l) = line {
                    r.admitted_path == "notes/current_operator_turns.json"
                        && r.locator.line_start == Some(l)
                        && content.contains("Use Sol Medium throughout")
                } else {
                    r.admitted_path == "project/src/protocol.rs"
                        && content.contains("enum RequestType")
                }
            })
        });
        if !present {
            misses.push(query);
        }
        assert_eq!(p.token_budget, 4096);
        assert!(p.total_tokens_used <= 4096);
        measurements.push(serde_json::json!({"query":query,"required_segment":segment,"required_line":line,"present":present,"latency_us":micros,"pack":p}));
    }
    for budget in [0, 1, 8, 32, 128, 4096] {
        let p = e
            .query(
                "What product and delivery form did the operator select for Lorengine?",
                QueryOptions {
                    token_budget: Some(budget),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(p.token_budget, budget);
        assert!(p.total_tokens_used <= budget);
    }
    let p = e
        .query(
            "What supersedes the historical host-only direction?",
            QueryOptions {
                exclude_paths: vec!["notes/08_35_transcript.json".into()],
                token_budget: Some(4096),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(items(&p)
        .iter()
        .all(|(_, _, r)| r.is_none_or(|r| r.admitted_path != "notes/08_35_transcript.json")));
    measurements.push(serde_json::json!({"case":"explicit-voice-exclusion","pack":p}));
    std::fs::write(
        evidence().join("exact-anchor-packs.json"),
        serde_json::to_vec_pretty(
            &serde_json::json!({"generation":g,"measurements":measurements,"misses":misses}),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(
        misses.is_empty(),
        "Exact mandatory anchor misses: {misses:?}"
    );
}

fn ranked(
    id: &str,
    path: &str,
    content: String,
    conversation: bool,
    authority: bool,
    score: f32,
) -> lorengine::fusion::RankedCandidate {
    let chunk:Chunk=serde_json::from_value(serde_json::json!({"id":id,"content_hash":"regression","file_path":path,"corpus":if conversation {"conversation"}else{"project"},"chunk_type":"document","language":null,"symbol":null,"section_headers":[],"content":content,"line_start":1,"line_end":1,"modified_at_unix_ms":0,"indexed_at_unix_ms":0,"session_id":null,"turn_start":null,"turn_end":null,"metadata":{}})).unwrap();
    lorengine::fusion::RankedCandidate {
        chunk,
        score,
        is_authority: authority,
        structural_score: 0.0,
        provenance: Provenance {
            planes: vec!["lexical".into()],
            scores: vec![score],
            reason: "budget unit case; not semantic evidence".into(),
        },
    }
}
#[test]
fn authority_and_long_history_do_not_starve_another_conversation_source() {
    let cfg = Config::default();
    let plan = lorengine::planner::plan("explore", &QueryOptions::default(), &cfg);
    let candidates = vec![
        ranked(
            "decision",
            "decisions.md",
            "a".repeat(600),
            true,
            true,
            10.0,
        ),
        ranked("history", "history.md", "n".repeat(1000), true, false, 9.0),
        ranked("short", "spoken.md", "v".repeat(64), true, false, 8.0),
        ranked("other", "code.rs", "d".repeat(64), false, false, 7.0),
    ];
    let p = lorengine::context::compile(&candidates, &plan, &cfg.retrieval, Some(400), 10);
    assert!(items(&p).iter().any(|(id, _, _)| *id == "short"));
    assert!(items(&p).iter().any(|(id, _, _)| *id == "decision"));
    let regular_tokens: usize = items(&p)
        .iter()
        .filter(|(id, _, _)| *id == "history" || *id == "short")
        .map(|(_, s, _)| s.chars().count().div_ceil(4))
        .sum();
    assert!(regular_tokens <= 120);
    assert!(p.total_tokens_used <= 400);
    let native = items(&p)
        .iter()
        .find(|(id, _, _)| *id == "history")
        .unwrap()
        .1
        .to_owned();
    assert!(native.chars().count().div_ceil(4) <= 60);
}
#[test]
fn quota_fragment_cannot_spend_result_slot_reserved_for_useful_other_source() {
    let cfg = Config::default();
    let plan = lorengine::planner::plan("explore", &QueryOptions::default(), &cfg);
    let candidates = vec![
        ranked(
            "long",
            "history.md",
            format!("{}\n{}", "n".repeat(235), "n".repeat(400)),
            true,
            false,
            9.0,
        ),
        ranked("fragment", "history.md", "f".repeat(400), true, false, 8.0),
        ranked("useful", "spoken.md", "s".repeat(64), true, false, 7.0),
        ranked("doc", "code.rs", "d".repeat(64), false, false, 6.0),
    ];
    let p = lorengine::context::compile(&candidates, &plan, &cfg.retrieval, Some(400), 2);
    assert!(items(&p).iter().any(|(id, _, _)| *id == "useful"));
    assert!(!items(&p).iter().any(|(id, _, _)| *id == "fragment"));
    assert!(p
        .omissions
        .iter()
        .any(|o| o.chunk_id == "fragment" && o.reason.contains("useful snippet")));
    assert_eq!(p.candidates_included, 2);
    assert!(p.total_tokens_used <= 400);
}
