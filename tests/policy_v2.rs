//! Compatibility and safety checks retained when v2 literal-folder tables became v3 role rules.
use lorengine::policy_v2::{self, CompiledPolicy, Metadata};
use sha2::{Digest, Sha256};
#[test]
fn policy_identity_is_exact_toml_bytes_and_page_uses_rules() {
    let bytes = include_str!("../policy/policy-v3.toml");
    assert_eq!(
        policy_v2::policy_sha256(),
        format!("{:x}", Sha256::digest(bytes))
    );
    assert_eq!(policy_v2::policy().schema, "lorengine.policy/v3");
    for r in &policy_v2::policy().rule {
        assert!(policy_v2::page().contains(&r.id));
    }
}
#[test]
fn strict_unknown_keys_invalid_action_duplicate_rule_and_unsafe_glob_refused() {
    let text = include_str!("../policy/policy-v3.toml");
    for s in [
        format!("mystery=1\n{text}"),
        text.replacen("action = \"never\"", "action = \"guess\"", 1),
        text.replacen("any:**/target/**", "any:../target/**", 1),
    ] {
        assert!(CompiledPolicy::parse(&s).is_err());
    }
}
#[test]
fn unsafe_nonregular_oversize_and_explicit_metadata_fail_closed() {
    for path in ["../escape.md", "/absolute.md", "a//b.md"] {
        let d = policy_v2::classify(&Metadata {
            path: path.into(),
            kind: "file".into(),
            bytes: 0,
            visibility: None,
            material_class: None,
        });
        assert_eq!(d.admission, "never");
    }
    let mut m = Metadata {
        path: "a.md".into(),
        kind: "symlink".into(),
        bytes: 0,
        visibility: None,
        material_class: None,
    };
    assert_eq!(policy_v2::classify(&m).rule, "non-regular");
    m.kind = "file".into();
    m.bytes = u64::MAX;
    assert_eq!(policy_v2::classify(&m).rule, "oversize");
    m.bytes = 0;
    m.visibility = Some("operator".into());
    assert_eq!(policy_v2::classify(&m).side, "private");
}
#[test]
fn recorded_moves_are_history_only_and_longest_prefix_wins() {
    assert_eq!(
        policy_v2::translate("02_divisions/zavent/zavent_sheets/src/main.rs"),
        "02C_zavent/zavent_sheets/src/main.rs"
    );
    assert_eq!(
        policy_v2::translate("unrecorded/source.rs"),
        "unrecorded/source.rs"
    );
}
#[test]
fn old_decision_actions_decode_and_old_census_still_loads() {
    for (old, new) in [
        ("index", "embed"),
        ("exclude", "never"),
        ("list-only", "list_only"),
    ] {
        let value = serde_json::json!({"namespace":"x","material":"record","admission":old,"side":"working","rule":"old","reason":"compatibility","prune":false});
        let d: policy_v2::Decision = serde_json::from_value(value).unwrap();
        assert_eq!(d.admission, new);
    }
    let old = serde_json::json!({"policy_sha256":"old","files":0,"by_admission":{},"by_material":{},"by_admission_material":{},"pruned_boundaries":0,"pruned_by_rule":{}});
    let c: policy_v2::PolicyCensus = serde_json::from_value(old).unwrap();
    assert!(c.by_rule.is_empty());
}
#[test]
fn malformed_missing_and_escaping_manifest_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("manifest.json");
    assert!(policy_v2::load_roots(&path).is_err());
    std::fs::write(&path, "{}").unwrap();
    assert!(policy_v2::load_roots(&path).is_err());
    std::fs::write(&path, r#"{"roots":["../escape"],"projects":{}}"#).unwrap();
    assert!(policy_v2::load_roots(&path).is_err());
}
#[test]
fn a_campaigns_own_top_level_records_are_admitted_and_his_words_never() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("ovrin.build.json");
    std::fs::write(
        &manifest,
        serde_json::json!({"roots":[{"role":"memory","dir":"06_memory"}],"projects":{},
            "index":{"path_base":"role_root","roles":{"memory":[
                {"class":"campaign_kernel","paths":["runs/**/OUTCOME.md"],"action":"embed","side":"working"}]}}})
        .to_string(),
    )
    .unwrap();
    let roots = policy_v2::load_roots(&manifest).unwrap();
    let policy = CompiledPolicy::parse(include_str!("../policy/policy-v3.toml")).unwrap();
    let decide = |path: &str| {
        policy_v2::classify_with(
            &Metadata {
                path: path.into(),
                kind: "file".into(),
                bytes: 2048,
                visibility: None,
                material_class: None,
            },
            &roots,
            &policy,
        )
    };
    for path in [
        "06_memory/runs/lorengine/2026-10-25_memory_back/PRE_FLIGHT.md",
        "06_memory/runs/qream/2026-10-08_campaign/wave1.json",
        "06_memory/runs/zerde/2026-10-10_record/BRIEF.md",
    ] {
        let d = decide(path);
        assert_eq!(
            (d.admission.as_str(), d.side.as_str()),
            ("embed", "working"),
            "{path}: {d:?}"
        );
        assert_eq!(d.rule, "campaign-root-records");
    }
    for (path, admission) in [
        // Deeper trees keep their own rules: work and reports are listed, not read.
        (
            "06_memory/runs/lorengine/2026-10-25_memory_back/work/L02/NOTES.md",
            "list_only",
        ),
        (
            "06_memory/runs/lorengine/2026-10-25_memory_back/reports/L02.md",
            "list_only",
        ),
        (
            "06_memory/runs/research/2026-10-13_argon_deep_research/REPORT.md",
            "list_only",
        ),
        (
            "06_memory/runs/qream/2026-10-01_master_frame/quotes.json",
            "never",
        ),
        (
            "06_memory/runs/vasm/2026-10-01_continuation/Quotes_npc.json",
            "never",
        ),
        (
            "06_memory/runs/soliton/2026-10-05_surface/HIS_WORDS.md",
            "never",
        ),
        (
            "06_memory/runs/zeno/2026-10-02_notes/meeting_transcript.md",
            "never",
        ),
        (
            "06_memory/runs/qream/2026-10-08_campaign/notes.txt",
            "never",
        ),
        (
            "06_memory/runs/qream/2026-10-08_campaign/session.jsonl",
            "never",
        ),
        ("06_memory/runs/qream/top.md", "never"),
    ] {
        let d = decide(path);
        assert_eq!(d.admission, admission, "{path}: {d:?}");
    }
    // Voice runs are read by their private readers only, never by the working walker.
    let d = decide("06_memory/runs/voice/2026-10-21_records/ledger.md");
    assert_ne!(d.side, "working", "{d:?}");
    let d = decide("06_memory/runs/qream/2026-10-08_campaign/ROADMAP.md");
    assert_eq!(d.admission, "embed");
    let mut big = Metadata {
        path: "06_memory/runs/qream/2026-10-08_campaign/wave2.json".into(),
        kind: "file".into(),
        bytes: 600 * 1024,
        visibility: None,
        material_class: None,
    };
    assert_eq!(
        policy_v2::classify_with(&big, &roots, &policy).admission,
        "never"
    );
    big.bytes = 512 * 1024;
    assert_eq!(
        policy_v2::classify_with(&big, &roots, &policy).admission,
        "embed"
    );
}
#[test]
fn first_party_scripts_skill_scripts_campaign_tools_and_guides_are_admitted_and_nothing_beside_them(
) {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("ovrin.build.json");
    std::fs::write(
        &manifest,
        serde_json::json!({"roots":[{"role":"memory","dir":"06_memory"},{"role":"governance","dir":"01_governance"}],"projects":{}})
            .to_string(),
    )
    .unwrap();
    let roots = policy_v2::load_roots(&manifest).unwrap();
    let policy = CompiledPolicy::parse(include_str!("../policy/policy-v3.toml")).unwrap();
    let decide = |path: &str, kind: &str| {
        policy_v2::classify_with(
            &Metadata {
                path: path.into(),
                kind: kind.into(),
                bytes: 2048,
                visibility: None,
                material_class: None,
            },
            &roots,
            &policy,
        )
    };
    for (path, rule) in [
        (".local/bin/build-slot", "home-local-bin-scripts"),
        (".local/bin/qream-guard.py", "home-local-bin-scripts"),
        (
            "01_governance/skills/swarm-campaign/scripts/outcome_check.py",
            "skill-scripts",
        ),
        (
            "01_governance/skills/swarm-campaign/scripts/lint",
            "skill-scripts",
        ),
        (
            "06_memory/runs/lorengine/2026-10-31_strengths/tools/cargo.sh",
            "campaign-tools-source",
        ),
        (
            "06_memory/runs/laptop/2026-10-31_handoff_import/OVRIN_HANDOFF/laptop/SETUP.md",
            "campaign-guides",
        ),
    ] {
        let d = decide(path, "file");
        assert_eq!(
            (d.admission.as_str(), d.side.as_str(), d.rule.as_str()),
            ("embed", "working", rule),
            "{path}: {d:?}"
        );
    }
    // The folders on the way to the hidden place are walked; nothing else hidden is.
    for path in [
        ".local",
        ".local/bin",
        "06_memory/runs/lorengine/2026-10-31_strengths/tools",
    ] {
        assert!(!decide(path, "directory").prune, "{path}");
    }
    for path in [
        ".local/share",
        ".config",
        ".local/share/ovrin-private",
        ".local/bin/__pycache__",
        "06_memory/runs/vasm/2026-10-18_dlss/tools/dotnet",
    ] {
        assert!(decide(path, "directory").prune, "{path}");
    }
    for path in [
        // Copies, data beside a script, other hidden files and records stay out.
        ".local/bin/build-slot.before-20261030-heat",
        ".local/bin/chatgpt-export.bak-20261002",
        ".local/bin/note-intake.T813-predecessor",
        ".local/bin/soliton.prev-0.5.23",
        ".local/bin/notes.md",
        ".local/share/opencode/x.sh",
        ".config/lorengine/working.toml",
        "06_memory/runs/lorengine/2026-10-31_strengths/tools/data.json",
        "06_memory/runs/laptop/2026-10-31_handoff_import/OVRIN_HANDOFF/laptop/personal/README.md",
        "06_memory/runs/laptop/2026-10-31_handoff_import/OVRIN_HANDOFF/laptop/files/SETUP.md",
        "06_memory/runs/qream/2026-10-12_x/wave3/README.md",
        "06_memory/runs/qream/2026-10-12_x/work/T1/README.md",
    ] {
        let d = decide(path, "file");
        assert!(
            !(d.admission == "embed" && d.side == "working"),
            "{path}: {d:?}"
        );
    }
}
