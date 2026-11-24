use lorengine::{config::Config, engine::Engine, types::*};
use lorengine::{context, fusion::RankedCandidate, planner};
use std::collections::BTreeMap;
fn chunk(id: &str, path: &str, content: &str) -> Chunk {
    Chunk {
        id: id.into(),
        content_hash: blake3::hash(content.as_bytes()).to_hex().to_string(),
        file_path: path.into(),
        corpus: CorpusKind::Project,
        chunk_type: ChunkType::Document,
        language: None,
        symbol: None,
        section_headers: vec![],
        content: content.into(),
        line_start: 1,
        line_end: 1,
        modified_at_unix_ms: 0,
        indexed_at_unix_ms: 0,
        session_id: None,
        turn_start: None,
        turn_end: None,
        metadata: BTreeMap::new(),
        source_reference: None,
    }
}
fn candidate(c: Chunk, score: f32, authority: bool) -> RankedCandidate {
    RankedCandidate {
        chunk: c,
        score,
        provenance: Provenance {
            planes: vec!["semantic".into()],
            scores: vec![score],
            reason: "regression-only input; not semantic proof".into(),
        },
        is_authority: authority,
        structural_score: 0.0,
    }
}
fn source(c: &mut Chunk, authority: AuthorityStanding, supersedes: Vec<String>) {
    c.source_reference = Some(SourceReference {
        schema_version: 1,
        source_id: c.id.clone(),
        source_kind: SourceKind::Document,
        admitted_path: c.file_path.clone(),
        admitted_blake3: c.content_hash.clone(),
        original_path: None,
        original_blake3: None,
        locator: SourceLocator::default(),
        standing: SourceStanding::Derived,
        authority,
        supersedes,
        annotations: BTreeMap::new(),
    });
}
#[test]
fn explicit_small_budgets_are_obeyed() {
    let cfg = Config::default();
    let plan = planner::plan("explore", &QueryOptions::default(), &cfg);
    let cs = vec![candidate(chunk("x", "x.md", &"😀".repeat(200)), 1.0, false)];
    for budget in [0, 1, 8, 23, 24, 127] {
        let p = context::compile(&cs, &plan, &cfg.retrieval, Some(budget), 10);
        assert_eq!(p.token_budget, budget);
        assert!(p.total_tokens_used <= budget);
    }
}
#[test]
fn required_anchor_survives_small_candidate_cap_and_reports_missing() {
    let p = private_root();
    std::fs::create_dir(p.path().join("notes")).unwrap();
    std::fs::write(
        p.path().join("notes/current.json"),
        "standalone current selected intent",
    )
    .unwrap();
    std::fs::write(
        p.path().join("README.md"),
        "canonical rule canonical rule canonical rule",
    )
    .unwrap();
    let mut cfg = Config::default();
    cfg.retrieval.max_candidates = 1;
    cfg.authority.guarantees.insert(
        "canonical".into(),
        vec!["notes/current.json".into(), "notes/absent.json".into()],
    );
    let e = Engine::open(p.path(), cfg).unwrap();
    e.sync().unwrap();
    let pack = e
        .query(
            "canonical rule",
            QueryOptions {
                limit: 1,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(pack
        .authority_anchors
        .iter()
        .any(|a| a.file_path == "notes/current.json"));
    assert!(pack
        .receipt
        .unwrap()
        .warnings
        .iter()
        .any(|w| w.contains("notes/absent.json")));
}
#[test]
fn explicit_supersession_beats_semantic_attraction_and_agent_cannot_override() {
    let cfg = Config::default();
    let plan = planner::plan("authority", &QueryOptions::default(), &cfg);
    let mut old = chunk("old", "old.md", "obsolete delivery");
    source(&mut old, AuthorityStanding::Operator, vec![]);
    let mut current = chunk("current", "current.md", "standalone delivery");
    source(
        &mut current,
        AuthorityStanding::Operator,
        vec!["old".into()],
    );
    let mut agent = chunk("agent", "agent.md", "agent proposal");
    source(&mut agent, AuthorityStanding::Agent, vec!["current".into()]);
    let cs = vec![
        candidate(old, 100.0, true),
        candidate(agent, 90.0, false),
        candidate(current, 0.01, true),
    ];
    let p = context::compile(&cs, &plan, &cfg.retrieval, Some(1000), 3);
    assert_eq!(p.authority_anchors[0].chunk_id, "current");
    assert!(!p.authority_anchors.iter().any(|a| a.chunk_id == "old"));
    assert!(p
        .supporting_evidence
        .iter()
        .any(|a| a.chunk_id == "old" && a.provenance.reason.contains("superseded")));
}
#[test]
fn exclusion_does_not_reactivate_superseded_instruction() {
    let root = private_root();
    std::fs::write(root.path().join("old.md"), "historical policy").unwrap();
    std::fs::write(root.path().join("current.md"), "standalone policy").unwrap();
    let cfg = Config::default();
    let initial = Engine::open(root.path(), cfg.clone()).unwrap();
    initial.sync().unwrap();
    let store = lorengine::store::Store::new(root.path());
    let mut g = store.load_current().unwrap().unwrap();
    let old_id = g
        .chunks
        .iter()
        .find(|c| c.file_path == "old.md")
        .unwrap()
        .id
        .clone();
    for c in &mut g.chunks {
        source(
            c,
            AuthorityStanding::Operator,
            if c.file_path == "current.md" {
                vec![old_id.clone()]
            } else {
                vec![]
            },
        );
    }
    store
        .commit(
            g.files,
            g.chunks,
            g.embeddings,
            g.manifest.model_identity,
            384,
        )
        .unwrap();
    let e = Engine::open(root.path(), cfg).unwrap();
    let p = e
        .query(
            "policy",
            QueryOptions {
                exclude_paths: vec!["current.md".into()],
                ..Default::default()
            },
        )
        .unwrap();
    assert!(p.authority_anchors.is_empty());
    assert!(p.primary_anchors.is_empty());
    assert!(p
        .supporting_evidence
        .iter()
        .any(|a| a.chunk_id == old_id && a.provenance.reason.contains("superseded")));
}
#[test]
fn incompatible_model_refuses_before_reuse_and_reembed_recovers() {
    let root = private_root();
    std::fs::write(root.path().join("README.md"), "example memory policy").unwrap();
    let cfg = Config::default();
    let e = Engine::open(root.path(), cfg.clone()).unwrap();
    let g = e.sync().unwrap();
    for (identity, dimensions) in [
        ("different-model", 384),
        (cfg.embedding.model_id.as_str(), 64),
        ("model-with-new-preprocessing", 384),
    ] {
        let mut other = cfg.clone();
        other.embedding.model_id = identity.into();
        other.embedding.dimensions = dimensions;
        let e = Engine::open(root.path(), other).unwrap();
        for error in [
            e.query("memory policy", QueryOptions::default())
                .unwrap_err(),
            e.index_path(std::path::Path::new("README.md")).unwrap_err(),
        ] {
            assert_eq!(error.public_class(), "embedding_failed");
            assert!(error.to_string().contains("deliberate reembed"));
        }
        assert_eq!(
            e.generation_info().unwrap().unwrap().generation_id,
            g.generation_id
        );
    }
    let mut other = cfg;
    other.embedding.model_id = "different-model".into();
    let e = Engine::open(root.path(), other).unwrap();
    let new = e.reembed().unwrap();
    assert_ne!(new.generation_id, g.generation_id);
    assert!(e.query("memory policy", QueryOptions::default()).is_ok());
    assert!(lorengine::store::Store::new(root.path())
        .load(&g.generation_id)
        .is_ok());
}
#[test]
fn frozen_real_questions_and_refinement() {
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../T01/fixtures/acceptance");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixture.join("manifest.json")).unwrap()).unwrap();
    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let root = tempfile::tempdir_in(&scratch).unwrap();
    for record in manifest["records"].as_array().unwrap() {
        let rel = record["path"].as_str().unwrap();
        let dest = root.path().join(rel);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::copy(fixture.join(rel), dest).unwrap();
    }
    let mut cfg = Config::default();
    cfg.corpus.roots = vec!["project/src".into(), "notes".into()];
    // No answer-specific authority guarantees or synthetic lineage for this evaluation.
    let e = Engine::open(root.path(), cfg).unwrap();
    let generation = e.sync().unwrap();
    let mut measurements = vec![];
    let questions = manifest["questions"]["held_out"].as_array().unwrap();
    for (i, q) in questions.iter().enumerate() {
        let query = q["query"].as_str().unwrap();
        let now = std::time::Instant::now();
        let pack = e
            .query(
                query,
                QueryOptions {
                    limit: 10,
                    token_budget: Some(4000),
                    ..Default::default()
                },
            )
            .unwrap();
        let micros = now.elapsed().as_micros();
        let serialized = serde_json::to_value(&pack).unwrap();
        let items = pack
            .primary_anchors
            .iter()
            .chain(pack.authority_anchors.iter())
            .map(|a| (a.file_path.as_str(), a.snippet.content.as_str()))
            .chain(
                pack.supporting_evidence
                    .iter()
                    .chain(pack.structural_neighbors.iter())
                    .map(|a| (a.file_path.as_str(), a.snippet.content.as_str())),
            )
            .collect::<Vec<_>>();
        let required = q["required_source"].as_str().unwrap();
        let source_recall = items.iter().any(|(p, _)| *p == required);
        let exact_answer_recall = items.iter().any(|(p, s)| {
            *p == required
                && s.contains(if i == 0 {
                    "The core goal is to build the standalone tools now"
                } else {
                    "Use Sol Medium throughout"
                })
        });
        measurements.push(serde_json::json!({"question":q,"latency_us":micros,"source_recall":source_recall,"exact_answer_recall":exact_answer_recall,"pack":serialized}));
    }
    let cases = [
        (
            "Where is RequestEnvelope defined in project/src/protocol.rs?",
            QueryIntent::SymbolPath,
        ),
        (
            "What policy constrains socket paths?",
            QueryIntent::Governance,
        ),
        (
            "How does local memory preserve source identity?",
            QueryIntent::Exploratory,
        ),
        (
            "What changed in project/src/config.rs?",
            QueryIntent::ChangeLocal,
        ),
        (
            "Which types are used by protocol.rs?",
            QueryIntent::Relationship,
        ),
    ];
    for (query, intent) in cases {
        let now = std::time::Instant::now();
        let p = e
            .query(
                query,
                QueryOptions {
                    intent_hint: Some(intent),
                    limit: 10,
                    token_budget: Some(3000),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(p.receipt.as_ref().unwrap().plan.intent, intent);
        measurements.push(
            serde_json::json!({"query":query,"latency_us":now.elapsed().as_micros(),"pack":p}),
        );
    }
    let p = e
        .query(
            "Which types are used by protocol.rs?",
            QueryOptions {
                exclude_paths: vec!["project/src/protocol.rs".into()],
                boost_paths: vec!["project/src".into()],
                intent_hint: Some(QueryIntent::Relationship),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(p
        .primary_anchors
        .iter()
        .chain(p.authority_anchors.iter())
        .all(|a| a.file_path != "project/src/protocol.rs"));
    assert!(p
        .supporting_evidence
        .iter()
        .chain(p.structural_neighbors.iter())
        .all(|a| a.file_path != "project/src/protocol.rs"));
    measurements.push(serde_json::json!({"case":"refinement","pack":p}));
    let out = std::path::PathBuf::from(
        std::env::var_os("T04_RECONCILIATION_EVIDENCE").expect("private revision evidence path required")
    ).join("real-questions.json");
    std::fs::write(out,serde_json::to_vec_pretty(&serde_json::json!({"scope":"five frozen raw copies; original verification and production semantics not established","generation":generation,"measurements":measurements})).unwrap()).unwrap();
}

fn private_root() -> tempfile::TempDir {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scratch");
    std::fs::create_dir_all(&p).unwrap();
    tempfile::tempdir_in(p).unwrap()
}
#[test]
fn compatibility_prevents_command_inference_and_publication() {
    use lorengine::config::EmbeddingBackendKind;
    let root = private_root();
    std::fs::write(root.path().join("README.md"), "authority policy").unwrap();
    let helper = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("instrumented_backend.py");
    let calls = root.path().join("calls.txt");
    let mut cfg = Config::default();
    cfg.embedding.backend = EmbeddingBackendKind::Command;
    cfg.embedding.model_id = "model/preprocess-v1".into();
    cfg.embedding.dimensions = 32;
    cfg.embedding.command = vec![
        "/usr/bin/python3".into(),
        helper.to_string_lossy().into_owned(),
        calls.to_string_lossy().into_owned(),
    ];
    let e = Engine::open(root.path(), cfg.clone()).unwrap();
    let original = e.sync().unwrap();
    let recorded = std::fs::read(&calls).unwrap();
    for (id, dim) in [
        ("other-model", 32),
        ("model/preprocess-v1", 64),
        ("model/preprocess-v2", 32),
    ] {
        let mut new = cfg.clone();
        new.embedding.model_id = id.into();
        new.embedding.dimensions = dim;
        let e = Engine::open(root.path(), new).unwrap();
        assert_eq!(
            e.query("policy", QueryOptions::default())
                .unwrap_err()
                .public_class(),
            "embedding_failed"
        );
        assert_eq!(
            e.index_path(std::path::Path::new("README.md"))
                .unwrap_err()
                .public_class(),
            "embedding_failed"
        );
        assert_eq!(std::fs::read(&calls).unwrap(), recorded);
        assert_eq!(
            e.generation_info().unwrap().unwrap().generation_id,
            original.generation_id
        );
        assert_eq!(e.generation_ids().unwrap().len(), 1);
    }
    assert!(e.query("policy", QueryOptions::default()).is_ok());
    assert_ne!(std::fs::read(&calls).unwrap(), recorded);
    let same = e.index_path(std::path::Path::new("README.md")).unwrap();
    assert_eq!(same.model_identity, original.model_identity);
    let mut new = cfg;
    new.embedding.model_id = "model/preprocess-v2".into();
    let e = Engine::open(root.path(), new).unwrap();
    let rebuilt = e.reembed().unwrap();
    assert_ne!(rebuilt.model_identity, original.model_identity);
    assert!(e.query("policy", QueryOptions::default()).is_ok());
    assert!(lorengine::store::Store::new(root.path())
        .load(&original.generation_id)
        .is_ok());
}
#[test]
fn failed_semantic_plane_returns_visible_lexical_degradation() {
    use lorengine::config::EmbeddingBackendKind;
    let root = private_root();
    std::fs::write(root.path().join("README.md"), "authority policy").unwrap();
    let helper = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("instrumented_backend.py");
    let calls = root.path().join("calls.txt");
    let mut cfg = Config::default();
    cfg.embedding.backend = EmbeddingBackendKind::Command;
    cfg.embedding.dimensions = 32;
    cfg.embedding.command = vec![
        "/usr/bin/python3".into(),
        helper.to_string_lossy().into_owned(),
        calls.to_string_lossy().into_owned(),
    ];
    let e = Engine::open(root.path(), cfg).unwrap();
    e.sync().unwrap();
    std::fs::write(root.path().join("fail"), "fail").unwrap();
    let p = e.query("policy", QueryOptions::default()).unwrap();
    assert!(p.candidates_included > 0);
    assert!(p
        .receipt
        .unwrap()
        .warnings
        .iter()
        .any(|w| w.contains("semantic plane unavailable")));
    assert!(p
        .authority_anchors
        .iter()
        .chain(p.primary_anchors.iter())
        .all(|a| !a.provenance.planes.iter().any(|s| s == "semantic")));
}
#[test]
fn exact_symbol_wins_over_directory_and_path_noise() {
    let root = private_root();
    std::fs::create_dir(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("src/protocol.rs"),"use std::io;\n\n#[derive(Debug)]\npub struct RequestEnvelope { pub id: u32 }\n\npub fn unrelated() {}\n").unwrap();
    let e = Engine::open(root.path(), Config::default()).unwrap();
    e.sync().unwrap();
    let p = e
        .query(
            "Where is RequestEnvelope defined in src/protocol.rs?",
            QueryOptions {
                limit: 1,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(p.primary_anchors[0]
        .snippet
        .content
        .contains("struct RequestEnvelope"));
    assert!(p.primary_anchors[0]
        .provenance
        .reason
        .contains("exact symbol match"));
}
#[test]
fn suppression_applies_to_ordinary_planes_before_ranking() {
    use lorengine::config::AuthorityTier;
    let root = private_root();
    std::fs::write(root.path().join("README.md"), "memory policy").unwrap();
    std::fs::write(root.path().join("low.md"), "memory policy").unwrap();
    let mut cfg = Config::default();
    cfg.authority
        .suppress
        .insert("low.md".into(), AuthorityTier::Low);
    let e = Engine::open(root.path(), cfg).unwrap();
    e.sync().unwrap();
    let p = e.query("memory policy", QueryOptions::default()).unwrap();
    let low = p
        .primary_anchors
        .iter()
        .chain(p.authority_anchors.iter())
        .find(|a| a.file_path == "low.md")
        .unwrap();
    assert!(low
        .provenance
        .reason
        .contains("authority suppression before selection"));
    let index = low
        .provenance
        .planes
        .iter()
        .position(|s| s == "lexical")
        .unwrap();
    assert!(low.provenance.scores[index] < 0.4);
}
#[test]
fn exclusions_and_zero_budget_report_required_anchor_omission() {
    let root = private_root();
    std::fs::write(root.path().join("README.md"), "canonical standalone policy").unwrap();
    let mut cfg = Config::default();
    cfg.authority
        .guarantees
        .insert("canonical".into(), vec!["README.md".into()]);
    let e = Engine::open(root.path(), cfg).unwrap();
    e.sync().unwrap();
    let budget = e
        .query(
            "canonical policy",
            QueryOptions {
                token_budget: Some(0),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(budget.total_tokens_used, 0);
    assert_eq!(budget.candidates_included, 0);
    assert!(budget
        .omissions
        .iter()
        .any(|o| o.file_path == "README.md" && o.reason.contains("token budget")));
    assert!(budget
        .receipt
        .unwrap()
        .warnings
        .iter()
        .any(|w| w.contains("README.md") && w.contains("budget")));
    let excluded = e
        .query(
            "canonical policy",
            QueryOptions {
                exclude_paths: vec!["README.md".into()],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(excluded.candidates_considered, 0);
    assert!(excluded
        .receipt
        .unwrap()
        .warnings
        .iter()
        .any(|w| w.contains("README.md") && w.contains("explicitly excluded")));
}
