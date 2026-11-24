//! Optional rerank stage: reorder, off state, degraded fallback, validation. Uses a deterministic
//! command fixture, so it proves wiring and receipts, not semantic quality.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use lorengine::config::Config;
use lorengine::engine::Engine;
use lorengine::types::{ContextPack, QueryOptions, RerankState};
use tempfile::TempDir;

const SCORER: &str = r#"#!/usr/bin/python3
import json, sys
req = json.load(sys.stdin)
if "FAIL" in req["query"]:
    sys.stderr.write("fixture failure"); sys.exit(3)
json.dump({"scores": [1.0 if "zebra" in d else 0.0 for d in req["documents"]]}, sys.stdout)
"#;

fn fixture() -> (TempDir, std::path::PathBuf) {
    let dir = TempDir::new().unwrap();
    let docs = dir.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(
        docs.join("a.md"),
        "# A\n\nalpha alpha alpha alpha policy notes about alpha.\n",
    )
    .unwrap();
    std::fs::write(
        docs.join("b.md"),
        "# B\n\nmentions alpha once, plus a zebra.\n",
    )
    .unwrap();
    std::fs::write(docs.join("c.md"), "# C\n\nunrelated gamma delta.\n").unwrap();
    let script = dir.path().join("scorer.py");
    std::fs::write(&script, SCORER).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    (dir, script)
}

fn config(script: Option<&Path>) -> Config {
    let mut config = Config::default();
    config.corpus.roots = vec!["docs".into()];
    config.corpus.chat_paths = vec![];
    config.embedding.dimensions = 64;
    if let Some(script) = script {
        config.rerank.enabled = true;
        config.rerank.model_id = "fixture-reranker".into();
        config.rerank.command = vec![script.to_string_lossy().into_owned()];
        config.rerank.depth = 10;
    }
    config
}

fn order(pack: &ContextPack) -> Vec<String> {
    let mut all = pack
        .authority_anchors
        .iter()
        .map(|a| (a.score, a.file_path.clone()))
        .chain(
            pack.primary_anchors
                .iter()
                .map(|a| (a.score, a.file_path.clone())),
        )
        .chain(
            pack.supporting_evidence
                .iter()
                .map(|a| (a.score, a.file_path.clone())),
        )
        .collect::<Vec<_>>();
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    all.into_iter().map(|(_, p)| p).collect()
}

#[test]
fn rerank_reorders_and_is_visible_in_receipt_and_health() {
    let (dir, script) = fixture();
    let off = Engine::open(dir.path(), config(None)).unwrap();
    off.sync().unwrap();
    let base = off.query("alpha", QueryOptions::default()).unwrap();
    assert_eq!(
        base.receipt
            .as_ref()
            .unwrap()
            .rerank
            .as_ref()
            .unwrap()
            .state,
        RerankState::Off
    );
    assert_eq!(
        order(&base)[0],
        "docs/a.md",
        "baseline lexical order puts a.md first"
    );

    let on = Engine::open(dir.path(), config(Some(&script))).unwrap();
    assert_eq!(
        on.health().unwrap().rerank_status.unwrap().state,
        RerankState::Unverified
    );
    let pack = on.query("alpha", QueryOptions::default()).unwrap();
    let rerank = pack.receipt.as_ref().unwrap().rerank.clone().unwrap();
    assert_eq!(rerank.state, RerankState::Active);
    assert!(rerank.scored >= 2);
    assert_eq!(
        order(&pack)[0],
        "docs/b.md",
        "reranker promotes the zebra document"
    );
    let first = pack
        .primary_anchors
        .iter()
        .chain(pack.authority_anchors.iter())
        .find(|a| a.file_path == "docs/b.md")
        .unwrap();
    assert!(first.provenance.planes.iter().any(|p| p == "rerank"));
}

#[test]
fn rerank_failure_degrades_and_keeps_fused_order() {
    let (dir, script) = fixture();
    let engine = Engine::open(dir.path(), config(Some(&script))).unwrap();
    engine.sync().unwrap();
    let pack = engine.query("alpha FAIL", QueryOptions::default()).unwrap();
    let receipt = pack.receipt.unwrap();
    assert_eq!(receipt.rerank.unwrap().state, RerankState::Degraded);
    assert!(receipt
        .warnings
        .iter()
        .any(|w| w.contains("rerank unavailable")));
}

#[test]
fn rerank_config_is_validated() {
    let error =
        Config::from_toml("[rerank]\nenabled = true\n").expect_err("incomplete rerank must fail");
    assert!(error.to_string().contains("rerank.enabled requires"));
    let error = Config::from_toml(
        "[rerank]\nenabled = true\nmodel_id = \"m\"\ncommand = [\"/bin/true\"]\ndepth = 101\n",
    )
    .expect_err("depth above 100 must fail");
    assert!(error.to_string().contains("depth"));
    Config::from_toml("[rerank]\nenabled = false\n").unwrap();
}
