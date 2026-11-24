use lorengine::{
    config::Config,
    corpus::CorpusPolicy,
    indexer,
    policy_v2::{self, CompiledPolicy, Metadata},
};
use serde_json::{json, Value};
use std::{fs, path::Path};
fn write(root: &Path, path: &str, text: &str) {
    let p = root.join(path);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}
fn fixture(v3: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut manifest: Value =
        serde_json::from_str(include_str!("fixtures/namespace-v3.json")).unwrap();
    let old: [(&str, &str); 10] = [
        ("constitution", "00_constitution"),
        ("governance", "01_governance"),
        ("ovrin", "02A_ovrin"),
        ("citium", "02B_citium"),
        ("zavent", "02C_zavent"),
        ("surface", "03_surface"),
        ("memory", "04_memory"),
        ("stratum", "80_stratum"),
        ("archive", "90_archive"),
        ("docs", "docs"),
    ];
    if !v3 {
        let roots = manifest["roots"].as_array().unwrap().clone();
        for project in manifest["projects"].as_object_mut().unwrap().values_mut() {
            for r in &roots {
                let role = r["role"].as_str().unwrap();
                let from = r["dir"].as_str().unwrap();
                let to = old.iter().find(|(k, _)| *k == role).unwrap().1;
                for field in ["root", "documentation"] {
                    if let Some(value) = project[field].as_str() {
                        if value == from || value.starts_with(&format!("{from}/")) {
                            project[field] = json!(format!("{to}{}", &value[from.len()..]));
                        }
                    }
                }
            }
        }
        manifest["roots"] = json!(old.iter().map(|(_, v)| *v).collect::<Vec<_>>());
        manifest["schema"] = json!("ovrin.namespace_build/v2");
    }
    let mut text = serde_json::to_string(&manifest).unwrap();
    // Equal text lengths isolate folder renaming from changes in manifest serialization size.
    text.extend(std::iter::repeat_n(' ', 200000 - text.chars().count()));
    fs::write(dir.path().join("ovrin.build.json"), text).unwrap();
    let roots = policy_v2::load_roots(&dir.path().join("ovrin.build.json")).unwrap();
    for (role, relative) in [
        ("constitution", "canon.md"),
        ("governance", "skills/demo/SKILL.md"),
        ("zavent", "lorengine/src/lib.rs"),
        ("zavent", "lorengine/target/src.rs"),
        ("zavent", "lorengine/vendor/a.rs"),
        ("zavent", "lorengine/movie.mp4"),
        ("zavent", "lorengine/ComfyUI/note.md"),
        ("memory", "runs/a/OUTCOME.md"),
        ("memory", "runs/a/reports/a.md"),
        ("memory", "runs/a/work/a.rs"),
        ("stratum", "README.md"),
        ("stratum", "payload.bin"),
        ("archive", "old.rs"),
        ("docs", "plans/now.md"),
    ] {
        write(
            dir.path(),
            &format!("{}/{relative}", roots.roles[role]),
            "Selected fixture text.\n",
        );
    }
    write(dir.path(), "loose.txt", "Outside all roots.\n");
    dir
}
fn config(root: &Path) -> Config {
    let mut c = Config::default();
    c.indexing.policy_v2 = true;
    c.indexing.namespace_manifest = Some(root.join("ovrin.build.json"));
    c
}
fn m(path: &str) -> Metadata {
    Metadata {
        path: path.into(),
        kind: "file".into(),
        bytes: 30,
        visibility: None,
        material_class: None,
    }
}
fn roots(dir: &Path) -> policy_v2::NamespaceRoots {
    policy_v2::load_roots(&dir.join("ovrin.build.json")).unwrap()
}
#[test]
fn v3_and_v2_real_manifest_rename_counts_and_policy_identity() {
    let (a, b) = (fixture(false), fixture(true));
    let ca = indexer::census(a.path(), &config(a.path()), &[a.path().into()]).unwrap();
    let cb = indexer::census(b.path(), &config(b.path()), &[b.path().into()]).unwrap();
    // Manifest bytes differ in size; admission/chunks of the manifest are compared, not its byte size.
    for (rule, count) in &ca.by_rule {
        let other = &cb.by_rule[rule];
        assert_eq!(
            (count.files, count.chunks),
            (other.files, other.chunks),
            "{rule}"
        );
        println!(
            "{rule}: v2={}/{} v3={}/{}",
            count.files, count.chunks, other.files, other.chunks
        );
    }
    assert_eq!(ca.by_rule.len(), cb.by_rule.len());
    assert_eq!(ca.policy_sha256, cb.policy_sha256);
    assert_eq!(ca.manifest_index_sha256, cb.manifest_index_sha256);
    assert_ne!(ca.manifest_sha256, cb.manifest_sha256);
    println!("policy_sha256={}", ca.policy_sha256);
}
#[test]
fn od_2026_10_13_04_r18_census_equals_prepare_rule_by_rule() {
    let root = fixture(true);
    let c = config(root.path());
    let scopes = [root.path().into()];
    let census = indexer::census(root.path(), &c, &scopes).unwrap();
    let prepared = indexer::prepare(root.path(), &c, &scopes).unwrap();
    assert_eq!(Some(&census), prepared.policy_census.as_ref());
    let count = &census.by_action["embed"];
    assert_eq!(count.chunks, prepared.chunks.len() as u64);
    assert_eq!(count.files, prepared.files.len() as u64);
}
#[test]
fn t029_050_outside_approved_locations_never_enters() {
    let root = fixture(true);
    let c = config(root.path());
    let prepared = indexer::prepare(root.path(), &c, &[root.path().into()]).unwrap();
    assert!(!prepared.files.iter().any(|f| f.path == "loose.txt"));
}
#[test]
fn t029_057_manifest_scope_change_changes_inventory_and_hash() {
    let root = fixture(true);
    let c = config(root.path());
    let before = indexer::census(root.path(), &c, &[root.path().into()]).unwrap();
    let path = root.path().join("ovrin.build.json");
    let mut v: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    v["index"]["roles"]["zavent"][0]["action"] = json!("never");
    fs::write(path, serde_json::to_vec(&v).unwrap()).unwrap();
    let after = indexer::census(root.path(), &c, &[root.path().into()]).unwrap();
    assert!(after.by_action["embed"].files < before.by_action["embed"].files);
    assert_ne!(after.manifest_index_sha256, before.manifest_index_sha256);
}
#[test]
fn t029_064_oversized_and_generated_are_rejected() {
    let root = fixture(true);
    let r = roots(root.path());
    let mut meta = m("04_zavent/lorengine/src/big.rs");
    meta.bytes = policy_v2::policy().engine.max_embed_bytes + 1;
    assert_eq!(policy_v2::classify_in(&meta, &r).admission, "never");
    for path in [
        "04_zavent/lorengine/target/a.rs",
        "04_zavent/lorengine/vendor/a.rs",
        "04_zavent/lorengine/build/a.rs",
    ] {
        assert_eq!(policy_v2::classify_in(&m(path), &r).admission, "never");
    }
}
#[test]
fn t029_065_media_excluded_even_under_embed_place() {
    let root = fixture(false);
    let mut r = roots(root.path());
    r.index = None;
    for ext in "mp4 mkv mov webm mp3 wav flac png jpg gif zip tar gz gguf safetensors onnx bin so"
        .split(' ')
    {
        assert_eq!(
            policy_v2::classify_in(&m(&format!("02C_zavent/lorengine/asset.{ext}")), &r).admission,
            "never",
            "{ext}"
        );
    }
}
#[test]
fn t029_069_only_kernel_classes_have_chunks() {
    let root = fixture(true);
    let census = indexer::census(root.path(), &config(root.path()), &[root.path().into()]).unwrap();
    assert!(census.by_action["embed"].chunks > 0);
    for (action, c) in &census.by_action {
        if action != "embed" {
            assert_eq!(c.chunks, 0);
        }
    }
}
#[test]
fn t029_081_pruned_folder_not_visited_and_scope_revocation_applies() {
    let root = fixture(true);
    let census = indexer::census(root.path(), &config(root.path()), &[root.path().into()]).unwrap();
    assert!(!census.explanations.keys().any(|k| k.contains("target/")));
    assert!(!census.explanations.keys().any(|k| k.contains("work/a.rs")));
    assert!(census.pruned_boundaries > 0);
    let direct = root.path().join("04_zavent/lorengine/target/src.rs");
    assert!(!CorpusPolicy::new(root.path(), &config(root.path()))
        .unwrap()
        .should_index(&direct)
        .unwrap());
}
#[test]
fn t029_052_project_documents_admitted_outputs_absent() {
    let root = fixture(true);
    let r = roots(root.path());
    assert_eq!(
        policy_v2::classify_in(&m("04_zavent/lorengine/src/lib.rs"), &r).admission,
        "embed"
    );
    assert_eq!(
        policy_v2::classify_in(&m("04_zavent/lorengine/dist/lib.rs"), &r).admission,
        "never"
    );
}
#[test]
fn t029_053_stratum_contracts_only() {
    let root = fixture(true);
    let mut r = roots(root.path());
    r.index = None;
    for path in [
        "80_stratum/README.md",
        "80_stratum/tools/source-manifest.json",
    ] {
        assert_eq!(policy_v2::classify_in(&m(path), &r).admission, "embed");
    }
    assert_eq!(
        policy_v2::classify_in(&m("80_stratum/tools/main.rs"), &r).admission,
        "never"
    );
}
#[test]
fn t029_054_named_app_trees_rejected() {
    let root = fixture(true);
    let r = roots(root.path());
    for name in ["ComfyUI", "DaVinci Resolve", "davinci_resolve"] {
        assert_eq!(
            policy_v2::classify_in(&m(&format!("04_zavent/lorengine/{name}/note.md")), &r)
                .admission,
            "never"
        );
    }
}
#[test]
fn t029_075_owned_skill_once_harness_link_never_followed() {
    let root = fixture(true);
    fs::create_dir_all(root.path().join(".codex/skills")).unwrap();
    std::os::unix::fs::symlink(
        root.path().join("01_governance/skills/demo"),
        root.path().join(".codex/skills/demo"),
    )
    .unwrap();
    let prepared =
        indexer::prepare(root.path(), &config(root.path()), &[root.path().into()]).unwrap();
    assert_eq!(
        prepared
            .files
            .iter()
            .filter(|f| f.path.ends_with("SKILL.md"))
            .count(),
        1
    );
}
#[test]
fn t029_068_selected_inventory_is_bounded() {
    let root = fixture(true);
    let c = indexer::census(root.path(), &config(root.path()), &[root.path().into()]).unwrap();
    assert!(c.by_action["embed"].chunks < 100);
}
fn custom(rules: &str) -> CompiledPolicy {
    CompiledPolicy::parse(&format!(
        "schema='lorengine.policy/v3'\n[engine]\ndefault='never'\nmax_embed_bytes=524288\n{rules}"
    ))
    .unwrap()
}
fn r(id: &str, action: &str, place: &str, extra: &str) -> String {
    format!("\n[[rule]]\nid='{id}'\naction='{action}'\nside='working'\nplace='{place}'\nreason='Fixture rule'\n{extra}\n")
}
fn check_policy(rules: &str, path: &str) -> policy_v2::Decision {
    let cp = custom(rules);
    policy_v2::classify_with(&m(path), &Default::default(), &cp)
}
#[test]
fn precedence_pruning_never() {
    let s = r("barrier", "never", "any:a/**", "prune=true")
        + &r("exception", "embed", "any:a/b/**", "override_parent=true");
    assert_eq!(check_policy(&s, "a/b/c.rs").rule, "barrier");
    assert_eq!(check_policy(&s, "a/b/c.rs").tier, "pruning_never");
}
#[test]
fn precedence_scoped_exception() {
    let s = r("parent", "list_only", "any:a/b/**", "")
        + &r("exception", "embed", "any:a/**", "override_parent=true");
    assert_eq!(check_policy(&s, "a/b/c.rs").rule, "exception");
    assert_eq!(check_policy(&s, "a/b/c.rs").tier, "scoped_exception");
}
#[test]
fn precedence_longest_literal_prefix() {
    let s = r("parent", "never", "any:a/**", "") + &r("child", "embed", "any:a/b/**", "");
    assert_eq!(check_policy(&s, "a/b/c.rs").rule, "child");
    assert_eq!(check_policy(&s, "a/b/c.rs").tier, "literal_prefix");
}
#[test]
fn precedence_stricter_action() {
    let s = r("embed", "embed", "any:a/**", "") + &r("list", "list_only", "any:a/**", "");
    assert_eq!(check_policy(&s, "a/c.rs").rule, "list");
    assert_eq!(check_policy(&s, "a/c.rs").tier, "stricter_action");
}
#[test]
fn precedence_earlier_rule() {
    let s = r("first", "embed", "any:a/**", "") + &r("second", "embed", "any:a/**", "");
    assert_eq!(check_policy(&s, "a/c.rs").rule, "first");
    assert_eq!(check_policy(&s, "a/c.rs").tier, "declaration_order");
}
#[test]
fn runtime_policy_scope_and_sha_change() {
    let root = fixture(true);
    let manifest = root.path().join("ovrin.build.json");
    let mut v: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("index");
    fs::write(&manifest, serde_json::to_vec(&v).unwrap()).unwrap();
    let cp = root.path().join("policy.toml");
    let mut c = config(root.path());
    c.indexing.policy_file = Some(cp.clone());
    let text = "schema='lorengine.policy/v3'\n[engine]\ndefault='never'\nmax_embed_bytes=524288\n"
        .to_owned()
        + &r("source", "embed", "project:lorengine/**", "");
    fs::write(&cp, &text).unwrap();
    let a = indexer::census(root.path(), &c, &[root.path().into()]).unwrap();
    fs::write(
        &cp,
        text.replace("project:lorengine/**", "project:lorengine/docs/**"),
    )
    .unwrap();
    let b = indexer::census(root.path(), &c, &[root.path().into()]).unwrap();
    assert_ne!(a.policy_sha256, b.policy_sha256);
    assert!(a.by_action["embed"].files > b.by_action.get("embed").map(|c| c.files).unwrap_or(0));
}
#[test]
fn manifest_override_is_named_and_explicit_role_wins() {
    let root = fixture(true);
    let mut roots = roots(root.path());
    roots.roles.insert("zavent".into(), "unrelated-name".into());
    roots.roots.insert("unrelated-name".into());
    let cp = custom(&r("contradicted", "never", "root:zavent/**", "prune=true"));
    let d = policy_v2::classify_with(&m("unrelated-name/a.rs"), &roots, &cp);
    assert_eq!(d.admission, "embed");
    assert_eq!(d.overridden_rules, ["contradicted"]);
    assert_eq!(d.tier, "manifest_index");
}
#[test]
fn unsupported_private_adapter_is_never_read_as_raw_text() {
    let root = fixture(true);
    write(
        root.path(),
        "06_memory/tracker/live/store/tracker.sqlite",
        "secret raw bytes\0",
    );
    let p = indexer::prepare(root.path(), &config(root.path()), &[root.path().into()]).unwrap();
    assert!(!p.files.iter().any(|f| f.path.ends_with("tracker.sqlite")));
    let c = p.policy_census.unwrap();
    assert!(c
        .explain("06_memory/tracker/live/store/tracker.sqlite")
        .is_none());
    assert!(!c.by_side.contains_key("private"));
    assert_eq!(
        policy_v2::classify_in(
            &m("06_memory/tracker/live/store/tracker.sqlite"),
            &roots(root.path())
        )
        .adapter
        .as_deref(),
        Some("tracker_rows")
    );
}

#[test]
fn manifest_content_gate_refuses_all_media_despite_broad_project_embed() {
    let root = fixture(true);
    let r = roots(root.path());
    for ext in "mp4 mkv mov webm mp3 wav flac png jpg gif zip tar gz gguf safetensors onnx bin so"
        .split(' ')
    {
        assert_eq!(
            policy_v2::classify_in(&m(&format!("04_zavent/lorengine/asset.{ext}")), &r).admission,
            "never",
            "{ext}"
        );
    }
}

#[test]
fn explicit_symlink_scope_cannot_bypass_no_follow() {
    let root = fixture(true);
    std::os::unix::fs::symlink(
        root.path().join("04_zavent/lorengine/src"),
        root.path().join("docs/linked-source"),
    )
    .unwrap();
    let path = root.path().join("docs/linked-source/lib.rs");
    assert!(indexer::census(root.path(), &config(root.path()), &[path]).is_err());
}

#[test]
fn native_private_sources_are_declared_but_never_read_as_working_text() {
    let root = fixture(true);
    let mut r = roots(root.path());
    r.index = None;
    for path in [
        ".claude/projects/a/session.jsonl",
        ".codex/sessions/a/session.jsonl",
        ".local/share/voxtype/meetings/a/transcript.json",
    ] {
        let d = policy_v2::classify_in(&m(path), &r);
        assert_eq!(
            (d.admission.as_str(), d.side.as_str()),
            ("embed", "private")
        );
    }
    assert_eq!(
        policy_v2::classify_in(&m(".local/share/ovrin-private/secret.md"), &r).admission,
        "never"
    );
}
