//! Actual census/explain/find paths, using only planted private data.
use super::*;
use crate::source_readers::Caller;
use serde_json::json;
fn put(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}
fn fixture() -> (tempfile::TempDir, Config) {
    let root = tempfile::tempdir().unwrap();
    let manifest = json!({"roots":[{"role":"zavent","dir":"products"},{"role":"memory","dir":"records"}],
    "projects":{"demo":{"root":"products/demo"}},
    "index":{"path_base":"role_root","roles":{
        "zavent":[{"class":"current_source_and_documents","paths":["**"],"action":"embed","side":"working"}],
        "memory":[{"class":"restricted","paths":["restricted/**"],"action":"list_only","side":"private"},
            {"class":"campaign_reports_reviews_work_scratch","paths":["runs/**/reports/**"],"action":"list_only","side":"working"}]
    }}});
    put(root.path(), "ovrin.build.json", &manifest.to_string());
    put(
        root.path(),
        "products/demo/src/lib.rs",
        "pub fn source() {}\n",
    );
    put(root.path(), "products/demo/src/empty.rs", "");
    put(
        root.path(),
        "records/runs/c/reports/public-report.md",
        "unread record\0",
    );
    put(
        root.path(),
        ".local/share/ovrin-private/planted.md",
        "PLANTED_PRIVATE_SENTINEL",
    );
    let mut config = Config::default();
    config.indexing.policy_v2 = true;
    config.indexing.namespace_manifest = Some(root.path().join("ovrin.build.json"));
    config.corpus.roots = vec![".".into()];
    (root, config)
}
fn side(root: &Path, kind: &str) -> SpokenSide {
    let mut caller = Caller::from_markers(root.join("own"), vec![root.join("campaign")], []);
    caller.session_verified = true;
    match kind {
        "worker" => caller.working_folder = root.join("campaign/worker"),
        "unknown" => caller.session_verified = false,
        "named-note-worker" => caller.agent_marker = true,
        "own" => (),
        _ => panic!("unknown fixture caller"),
    }
    let directive = root.join("directive.md");
    put(
        root,
        "directive.md",
        "A directive naming a planted note remains a worker directive.",
    );
    query_stores::spoken_side_for(&caller, Some(&directive))
}
#[test]
fn denied_private_sources_and_aliases_change_no_counts_names_or_omissions() {
    for kind in ["worker", "unknown", "named-note-worker"] {
        let (root, config) = fixture();
        let side = side(root.path(), kind);
        assert!(!side.allowed);
        let before = census_for(root.path(), &config, &[root.path().into()], &side).unwrap();
        assert!(before.omissions.is_empty());
        put(
            root.path(),
            "records/restricted/hidden-note.md",
            "PLANTED_PRIVATE_SENTINEL",
        );
        put(
            root.path(),
            "records/runs/voice/secret-note/audio.wav",
            "PLANTED_PRIVATE_SENTINEL",
        );
        std::os::unix::fs::symlink(
            root.path().join(".local/share/ovrin-private/planted.md"),
            root.path().join("products/demo/private-alias.md"),
        )
        .unwrap();
        let after = census_for(root.path(), &config, &[root.path().into()], &side).unwrap();
        assert_eq!(
            before, after,
            "{kind}: private additions must not change any observation tally"
        );
        let encoded = serde_json::to_string(&after).unwrap();
        for denied in [
            "hidden-note",
            "secret-note",
            "private-alias",
            "PLANTED_PRIVATE_SENTINEL",
        ] {
            assert!(!encoded.contains(denied), "{kind}: {denied}");
        }
        for path in [
            "records/restricted/hidden-note.md",
            "records/runs/voice/secret-note/audio.wav",
            "products/demo/private-alias.md",
        ] {
            let error = policy_explain_for(root.path(), &config, Path::new(path), &side)
                .unwrap_err()
                .to_string();
            assert_eq!(
                error,
                "unsupported or malformed input: source unavailable for this caller"
            );
        }
        let pointers = listed_pointers_for(root.path(), &config, "note", &side).unwrap();
        assert!(pointers.is_empty());
        assert_eq!(
            listed_pointers_for(root.path(), &config, "public-report.md", &side)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            policy_explain_for(
                root.path(),
                &config,
                Path::new("products/demo/src/lib.rs"),
                &side
            )
            .unwrap()
            .admission,
            "embed"
        );
    }
}
#[test]
fn denied_configured_scopes_are_filtered_before_confinement_or_enumeration() {
    let (root, mut config) = fixture();
    let side = side(root.path(), "worker");
    put(
        root.path(),
        "records/restricted/hidden.md",
        "PLANTED_PRIVATE_SENTINEL",
    );
    std::os::unix::fs::symlink(
        root.path().join(".local/share/ovrin-private"),
        root.path().join("products/demo/alias-dir"),
    )
    .unwrap();
    config.corpus.roots = vec![
        "records/restricted".into(),
        "products/demo/alias-dir".into(),
    ];
    let policy = observation_policy(root.path(), &config, &side)
        .unwrap()
        .unwrap();
    assert!(observation_scopes(&policy, &config, &side)
        .unwrap()
        .is_empty());
    let census = census_for(root.path(), &config, &config.corpus.roots, &side).unwrap();
    assert_eq!(census.files, 0);
    assert_eq!(census.pruned_boundaries, 0);
    assert!(census.explanations.is_empty());
    assert!(census.omissions.is_empty());
}
#[test]
fn own_session_can_explain_declared_private_metadata_while_worker_cannot() {
    let (root, config) = fixture();
    put(
        root.path(),
        "records/restricted/hidden.md",
        "PLANTED_PRIVATE_SENTINEL",
    );
    let own = side(root.path(), "own");
    assert!(own.allowed);
    let decision = policy_explain_for(
        root.path(),
        &config,
        Path::new("records/restricted/hidden.md"),
        &own,
    )
    .unwrap();
    assert_eq!(decision.side, "private");
    let census = census_for(root.path(), &config, &[root.path().into()], &own).unwrap();
    assert!(census.omissions.contains_key("unavailable_or_unsearchable"));
    // It remains the working census, never a raw-private content reader.
    assert!(!census.by_side.contains_key("private"));
}
#[test]
fn explain_without_a_policy_says_so_and_still_refuses_private_paths() {
    let (root, mut config) = fixture();
    config.indexing.policy_v2 = false;
    for kind in ["own", "unknown", "worker"] {
        let error = policy_explain_for(
            root.path(),
            &config,
            &root.path().join("products/demo/src/lib.rs"),
            &side(root.path(), kind),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("no admission policy"), "{kind}: {error}");
        assert!(!error.contains("caller"), "{kind}: {error}");
    }
    let error = policy_explain_for(
        root.path(),
        &config,
        &root.path().join(".local/share/ovrin-private/planted.md"),
        &side(root.path(), "unknown"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("source unavailable for this caller"),
        "{error}"
    );
}
