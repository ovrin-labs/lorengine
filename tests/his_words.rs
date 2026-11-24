//! All text in these fixtures is planted, never copied from a real store.
use lorengine::source_readers::*;
use serde_json::json;
use std::{fs, path::Path};
fn put(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}
fn fixtures() -> (tempfile::TempDir, Vec<SourceRoot>) {
    use sha2::{Digest, Sha256};
    let t = tempfile::tempdir().unwrap();
    put(t.path(), "claude/project/session.jsonl", concat!(
        "{\"sessionId\":\"planted-claude\",\"uuid\":\"u\",\"message\":{\"role\":\"user\",\"content\":\"planted typed intent\\nAPI_KEY=planted-secret\"}}\n",
        "{\"sessionId\":\"planted-claude\",\"message\":{\"role\":\"assistant\",\"content\":\"planted assistant\"}}\n",
        "{\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"content\":\"planted tool\"}]}}\n"));
    put(t.path(), "codex/rollout.jsonl", concat!(
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"planted-codex\"}}\n",
        "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"planted codex intent\"}]}}\n",
        "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"planted assistant\"}]}}\n"));
    put(t.path(), "chatgpt/raw/conversation.json", &json!({"conversation_id":"planted-chatgpt","mapping":{
        "u":{"message":{"id":"u","author":{"role":"user"},"content":{"parts":["planted export intent"]}}},
        "a":{"message":{"author":{"role":"assistant"},"content":{"parts":["planted assistant"]}}}
    }}).to_string());
    put(
        t.path(),
        "voice/meeting/transcript.json",
        &json!({"segments":[
            {"source":"microphone","speaker_id":"You","chunk_id":0,"text":"planted spoken intent"},
            {"source":"loopback","speaker_id":"other","chunk_id":1,"text":"planted stranger"}
        ]})
        .to_string(),
    );
    let original = t.path().join("corrected/meeting/transcript.json");
    put(
        t.path(),
        "corrected/meeting/transcript.json",
        &json!({"segments":[
            {"source":"microphone","speaker_id":"You","chunk_id":0,"text":"planted original"}
        ]})
        .to_string(),
    );
    let corrected = "[0] planted corrected intent\n## Editorial ledger\nplanted editor\n";
    put(
        t.path(),
        "corrected/meeting/corrected_transcript.md",
        corrected,
    );
    put(t.path(), "corrected/meeting/corrections.json", &json!({"source":{"kind":"voxtype","path":original,"ref":"voxtype:planted","units":1},"outputs":{"corrected_transcript.md":format!("{:x}",Sha256::digest(corrected))}}).to_string());
    put(t.path(), "ledgers/meeting/ledger.json", &json!([{"id":"planted-ledger-item","capture":"planted captured intent","sources":["voxtype:planted:0@42"]}]).to_string());
    let db = t.path().join("opencode.db");
    {
        let db = rusqlite::Connection::open(&db).unwrap();
        db.execute_batch("CREATE TABLE session(id TEXT); CREATE TABLE message(id TEXT,session_id TEXT,data TEXT); CREATE TABLE part(id TEXT,message_id TEXT,session_id TEXT,data TEXT); INSERT INTO session VALUES('planted-opencode');").unwrap();
        for (id, role, text) in [
            ("u", "user", "planted opencode intent"),
            ("a", "assistant", "planted assistant"),
            ("t", "tool", "planted tool"),
        ] {
            db.execute(
                "INSERT INTO message VALUES(?1,'planted-opencode',?2)",
                rusqlite::params![id, json!({"role":role}).to_string()],
            )
            .unwrap();
            db.execute(
                "INSERT INTO part VALUES(?1,?1,'planted-opencode',?2)",
                rusqlite::params![id, json!({"type":"text","text":text}).to_string()],
            )
            .unwrap();
        }
    }
    let roots = [
        (Kind::Claude, "claude"),
        (Kind::Codex, "codex"),
        (Kind::Chatgpt, "chatgpt"),
        (Kind::Voxtype, "voice"),
        (Kind::CorrectedVoice, "corrected"),
        (Kind::VoiceLedger, "ledgers"),
        (Kind::Opencode, "opencode.db"),
    ]
    .into_iter()
    .map(|(kind, path)| SourceRoot {
        kind,
        path: t.path().join(path),
    })
    .collect();
    (t, roots)
}
#[test]
fn seven_stores_emit_only_his_turns_with_reopen_and_layers() {
    let (_t, roots) = fixtures();
    let mut chunks = Vec::new();
    let census = read_sources(&roots, |c| chunks.push(c));
    assert_eq!(chunks.len(), 7);
    // The ledger capture is an editor's derived record, not one of his turns.
    assert_eq!(census.roots.iter().map(|c| c.his_turns).sum::<u64>(), 6);
    for (root, chunk) in roots.iter().zip(&chunks) {
        // Corrected records are emitted last, so test membership rather than order.
        assert!(chunks.iter().any(|c| c.kind == root.kind));
        let expected = if chunk.kind == Kind::VoiceLedger {
            Author::Editor
        } else {
            Author::Operator
        };
        assert_eq!(chunk.author, expected);
        assert_eq!(
            chunk.metadata["author"],
            format!("{expected:?}").to_lowercase()
        );
        assert!(chunk.metadata.contains_key("period"));
        assert!(!chunk.reopen.is_empty());
        if chunk.kind == Kind::Claude {
            let reopen: serde_json::Value = serde_json::from_str(&chunk.reopen).unwrap();
            assert_eq!(
                reopen["command"],
                json!(["claude", "--resume", "planted-claude"])
            );
            assert!(reopen["project_folder"]
                .as_str()
                .unwrap()
                .ends_with("claude/project"));
        }
        if chunk.kind == Kind::Codex {
            let reopen: serde_json::Value = serde_json::from_str(&chunk.reopen).unwrap();
            assert_eq!(
                reopen["command"],
                json!(["codex", "resume", "planted-codex"])
            );
        }
        let reopen: serde_json::Value = serde_json::from_str(&chunk.reopen).unwrap();
        assert!(reopen["source"]
            .as_str()
            .unwrap()
            .starts_with(_t.path().to_str().unwrap()));
        assert!(reopen["session_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()));
        let expected_session = match chunk.kind {
            Kind::Claude => "planted-claude".into(),
            Kind::Codex => "planted-codex".into(),
            Kind::Chatgpt => "planted-chatgpt".into(),
            Kind::Opencode => "planted-opencode".into(),
            Kind::Voxtype => _t.path().join("voice/meeting").display().to_string(),
            Kind::CorrectedVoice => _t.path().join("corrected/meeting").display().to_string(),
            Kind::VoiceLedger => _t
                .path()
                .join("ledgers/meeting/ledger.json")
                .display()
                .to_string(),
        };
        assert_eq!(reopen["session_id"], expected_session);
        assert!(chunk.metadata.contains_key("layer"));
    }
    assert_eq!(
        chunks
            .iter()
            .filter(|c| c.metadata["layer"] == "typed")
            .count(),
        4
    );
    assert_eq!(
        chunks
            .iter()
            .filter(|c| c.metadata["layer"] == "spoken")
            .count(),
        2
    );
    let ledger = chunks.iter().find(|c| c.kind == Kind::VoiceLedger).unwrap();
    assert_eq!(ledger.metadata["source_offset"], "42");
    assert_eq!(ledger.metadata["ledger_item_offset"], "0");
    assert_eq!(ledger.metadata["sources"], "voxtype:planted:0@42");
}
#[test]
fn planted_secret_masked_assistant_tool_editor_never_emitted() {
    let (_t, roots) = fixtures();
    let mut chunks = Vec::new();
    let census = read_sources(&roots, |c| chunks.push(c));
    assert!(chunks.iter().any(|c| c.text.contains("[MASKED]")));
    for chunk in chunks {
        for forbidden in [
            "planted-secret",
            "planted assistant",
            "planted tool",
            "planted editor",
            "planted stranger",
        ] {
            assert!(!chunk.text.contains(forbidden));
        }
    }
    assert!(census
        .roots
        .iter()
        .any(|c| c.omissions.contains_key("assistant_turn")));
    assert!(census
        .roots
        .iter()
        .any(|c| c.omissions.contains_key("tool_output")));
    assert!(census
        .roots
        .iter()
        .any(|c| c.omissions.contains_key("editor_text")));
}
#[test]
fn one_conversion_stable_with_conversation_provenance() {
    let (_t, roots) = fixtures();
    let mut a = Vec::new();
    let mut b = Vec::new();
    read_sources(&roots, |c| a.push(to_index_chunk(&c)));
    read_sources(&roots, |c| b.push(to_index_chunk(&c)));
    assert_eq!(a, b);
    for chunk in a {
        assert_eq!(chunk.corpus, lorengine::types::CorpusKind::Conversation);
        assert_eq!(
            chunk.content_hash,
            blake3::hash(chunk.content.as_bytes()).to_hex().to_string()
        );
        assert_eq!(chunk.metadata["side"], "private");
        assert!(chunk.turn_start.is_some_and(|n| n > 0));
        assert!(chunk.session_id.is_some());
    }
}
#[test]
fn caller_policy_filters_spoken_before_reading_campaign_and_environment_marker() {
    let (t, roots) = fixtures();
    for (cwd, marker, expected) in [
        ("own", false, 7),
        ("campaign/task", false, 0),
        ("own", true, 0),
        ("campaign/../own", false, 7),
        ("campaign-neighbor", false, 7),
    ] {
        let caller = {
            let mut caller =
                Caller::from_markers(t.path().join(cwd), vec![t.path().join("campaign")], []);
            caller.agent_marker = marker;
            caller.session_verified = true;
            caller
        };
        let mut chunks = Vec::new();
        let census = read_sources_for(&roots, &caller, |c| chunks.push(c));
        assert_eq!(chunks.len(), expected);
        assert_eq!(sides_for(&caller).spoken, expected == 7);
        if expected == 0 {
            assert!(chunks.iter().all(|c| c.metadata["layer"] != "spoken"));
            assert!(census
                .roots
                .iter()
                .all(|c| !matches!(c.kind.as_str(), "Voxtype" | "CorrectedVoice")));
        }
    }
}
#[test]
fn opencode_missing_changed_schema_and_readonly() {
    let (t, roots) = fixtures();
    let db = t.path().join("opencode.db");
    let before = fs::read(&db).unwrap();
    read_sources(&roots, |_| {});
    assert_eq!(before, fs::read(&db).unwrap());
    assert!(!db.with_extension("db-wal").exists());
    assert!(!db.with_extension("db-shm").exists());
    let changed = t.path().join("changed.db");
    rusqlite::Connection::open(&changed).unwrap();
    let census = read_sources(
        &[
            SourceRoot {
                kind: Kind::Opencode,
                path: changed,
            },
            SourceRoot {
                kind: Kind::Opencode,
                path: t.path().join("missing.db"),
            },
        ],
        |_| panic!("no chunks"),
    );
    assert_eq!(census.roots[0].omissions["opencode_schema_changed"], 1);
    assert_eq!(census.roots[1].omissions["missing_root"], 1);
}
#[test]
fn harness_environment_marker_presence_denies_spoken() {
    let (t, roots) = fixtures();
    for key in [
        "CLAUDE_AGENT_ID",
        "CODEX_AGENT_ID",
        "OPENCODE_AGENT_ID",
        "LORENGINE_AGENT",
        "CAMPAIGN_ROOT",
        "QREAM_CAMPAIGN",
    ] {
        let caller =
            Caller::from_markers(t.path().join("own"), vec![], [(key.into(), String::new())]);
        let mut count = 0;
        read_sources_for(&roots, &caller, |c| {
            assert_ne!(c.metadata["layer"], "spoken");
            count += 1;
        });
        assert_eq!(
            count, 0,
            "closed callers receive no operator-authored native turns"
        );
    }
}

#[test]
fn symlink_campaign_and_missing_child_cannot_grant_spoken() {
    let t = tempfile::tempdir().unwrap();
    let campaign = t.path().join("campaign");
    fs::create_dir(&campaign).unwrap();
    let alias = t.path().join("alias");
    std::os::unix::fs::symlink(&campaign, &alias).unwrap();
    let caller = {
        let mut caller = Caller::from_markers(alias.join("missing-child"), vec![campaign], []);
        caller.agent_marker = false;
        caller.session_verified = true;
        caller
    };
    assert!(!sides_for(&caller).spoken);
}
#[test]
fn multipart_turn_numbers_are_session_local() {
    let t = tempfile::tempdir().unwrap();
    let root = SourceRoot {
        kind: Kind::Claude,
        path: t.path().join("claude"),
    };
    let mut records = String::new();
    for (session, id) in [("one", "u1"), ("one", "u2"), ("two", "u1")] {
        records.push_str(&json!({"sessionId":session,"uuid":id,"message":{"role":"user","content":[{"type":"text","text":"planted first part"},{"type":"text","text":"planted second part"}]}}).to_string());
        records.push('\n');
    }
    put(t.path(), "claude/session.jsonl", &records);
    let mut chunks = Vec::new();
    let census = read_sources(&[root], |c| chunks.push(c));
    assert_eq!(census.roots[0].his_turns, 3);
    assert_eq!(
        chunks.iter().map(|c| c.turn).collect::<Vec<_>>(),
        vec![1, 1, 2, 2, 1, 1]
    );
}

#[test]
fn direct_terminal_seat_requires_a_complete_non_agent_ancestry() {
    use lorengine::source_readers::{
        caller::{direct_terminal_identity, direct_terminal_is_own},
        CallerIdentity,
    };
    let temp = tempfile::tempdir().unwrap();
    let proc_root = temp.path().join("proc");
    let home = temp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let caller = {
        let mut caller = Caller::from_markers(home.clone(), vec![home.join("campaigns")], []);
        caller.agent_marker = false;
        caller.session_verified = false;
        caller
    };
    let plant = |pid: u32, parent: u32, name: &str, args: &str| {
        let dir = proc_root.join(pid.to_string());
        fs::create_dir_all(&dir).unwrap();
        let mut fields = vec!["0".to_string(); 20];
        fields[0] = "S".into();
        fields[1] = parent.to_string();
        fields[19] = "123".into();
        fs::write(
            dir.join("stat"),
            format!("{pid} ({name}) {}", fields.join(" ")),
        )
        .unwrap();
        let exe = dir.join("exe");
        if exe.symlink_metadata().is_ok() {
            fs::remove_file(&exe).unwrap();
        }
        std::os::unix::fs::symlink(format!("/usr/bin/{name}"), exe).unwrap();
        fs::write(dir.join("cmdline"), format!("{args}\0")).unwrap();
    };
    plant(1, 0, "systemd", "systemd");
    plant(10, 1, "alacritty", "alacritty");
    plant(20, 10, "bash", "bash");
    plant(30, 20, "lorengine", "lorengine ask orchard");
    assert!(direct_terminal_is_own(&caller, true, true, &proc_root, 30));
    assert_eq!(
        direct_terminal_identity(&caller, true, true, &proc_root, 30),
        CallerIdentity::Own
    );
    plant(30, 20, "lorengine", "lorengine ask what changed in codex");
    assert!(direct_terminal_is_own(&caller, true, true, &proc_root, 30));
    plant(30, 20, "lorengine-tui", "lorengine-tui");
    assert!(direct_terminal_is_own(&caller, true, true, &proc_root, 30));
    for (input, output) in [(false, true), (true, false), (false, false)] {
        assert_eq!(
            direct_terminal_identity(&caller, input, output, &proc_root, 30),
            CallerIdentity::Unknown
        );
        assert!(!direct_terminal_is_own(
            &caller, input, output, &proc_root, 30
        ));
    }
    for runner in [
        "codex",
        "claude",
        "opencode",
        "qream",
        "herdr",
        "tmux",
        "unknown-runner",
    ] {
        plant(10, 1, runner, runner);
        assert_eq!(
            direct_terminal_identity(&caller, true, true, &proc_root, 30),
            if matches!(runner, "tmux" | "unknown-runner") {
                CallerIdentity::Unknown
            } else {
                CallerIdentity::Worker
            }
        );
        assert!(
            !direct_terminal_is_own(&caller, true, true, &proc_root, 30),
            "{runner}"
        );
    }
    // A renamed shell wrapper and a detached multiplexer do not grant a fresh identity.
    plant(10, 1, "bash", "bash /opt/claude/runner.sh");
    assert!(!direct_terminal_is_own(&caller, true, true, &proc_root, 30));
    plant(10, 1, "tmux", "tmux: server");
    assert!(!direct_terminal_is_own(&caller, true, true, &proc_root, 30));
    plant(10, 1, "alacritty", "alacritty");
    let marked = {
        let mut caller = Caller::from_markers(home.clone(), caller.campaign_roots.clone(), []);
        caller.agent_marker = true;
        caller
    };
    assert!(!direct_terminal_is_own(&marked, true, true, &proc_root, 30));
    let campaign = {
        let mut caller = Caller::from_markers(
            home.join("campaigns/task"),
            caller.campaign_roots.clone(),
            [],
        );
        caller.agent_marker = false;
        caller.session_verified = false;
        caller
    };
    assert!(!direct_terminal_is_own(
        &campaign, true, true, &proc_root, 30
    ));
    plant(10, 20, "alacritty", "alacritty");
    assert!(!direct_terminal_is_own(&caller, true, true, &proc_root, 30));
    plant(10, 99, "alacritty", "alacritty");
    assert!(!direct_terminal_is_own(&caller, true, true, &proc_root, 30));
    plant(10, 1, "alacritty", "alacritty");
    fs::write(proc_root.join("1/stat"), "malformed").unwrap();
    assert!(!direct_terminal_is_own(&caller, true, true, &proc_root, 30));
}

#[test]
fn authored_passage_boundary_is_shared_and_native_unknowns_fail_closed() {
    use lorengine::source_readers::{authored_passage_allowed, CallerIdentity::*};
    for identity in [Worker, Unknown] {
        for author in ["operator", "Operator", " user ", "human", "You"] {
            assert!(!authored_passage_allowed(identity, Some(author), false));
            assert!(!authored_passage_allowed(identity, Some(author), true));
        }
        for author in [None, Some("unknown"), Some("tool"), Some("editor")] {
            assert!(!authored_passage_allowed(identity, author, true));
        }
        for author in ["assistant", "agent", "Assistant"] {
            assert!(authored_passage_allowed(identity, Some(author), true));
        }
        assert!(authored_passage_allowed(identity, None, false));
    }
    for author in [None, Some("operator"), Some("assistant"), Some("tool")] {
        assert!(authored_passage_allowed(Own, author, true));
    }
}
