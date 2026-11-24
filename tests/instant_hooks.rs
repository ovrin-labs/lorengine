use lorengine::{instant_hooks::*, light_store::LightStore, types::*};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};
fn plant(path: &Path, marker: &str) {
    drop(LightStore::open(path).unwrap());
    let text = format!("nebula orchard {marker}");
    let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
    let chunk = Chunk {
        id: marker.into(),
        content_hash: hash.clone(),
        file_path: format!("fixture/{marker}.md"),
        corpus: CorpusKind::Conversation,
        chunk_type: ChunkType::Conversation,
        language: None,
        symbol: None,
        section_headers: vec![],
        content: String::new(),
        line_start: 7,
        line_end: 9,
        modified_at_unix_ms: 0,
        indexed_at_unix_ms: 0,
        session_id: Some(format!("session-{marker}")),
        turn_start: Some(2),
        turn_end: Some(3),
        metadata: BTreeMap::from([
            (
                "author".into(),
                if marker == "PRIVATE_ENTRY" {
                    "operator".into()
                } else {
                    "assistant".into()
                },
            ),
            (
                "layer".into(),
                if marker == "PRIVATE_ENTRY" {
                    "corrected".into()
                } else {
                    "derived".into()
                },
            ),
        ]),
        source_reference: Some(SourceReference {
            schema_version: 1,
            source_id: marker.into(),
            source_kind: SourceKind::Document,
            admitted_path: format!("fixture/{marker}.md"),
            admitted_blake3: hash.clone(),
            original_path: None,
            original_blake3: None,
            locator: SourceLocator {
                line_start: Some(7),
                line_end: Some(9),
                ..Default::default()
            },
            standing: SourceStanding::Original,
            authority: AuthorityStanding::Governance,
            supersedes: vec![],
            annotations: BTreeMap::new(),
        }),
    };
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute(
        "INSERT INTO files VALUES (?1,?2)",
        rusqlite::params![chunk.file_path, "{}"],
    )
    .unwrap();
    db.execute(
        "INSERT INTO chunks VALUES (?1,?2,?3,?4,?5)",
        rusqlite::params![
            marker,
            hash,
            chunk.file_path,
            text,
            serde_json::to_string(&chunk).unwrap()
        ],
    )
    .unwrap();
    let vector = lorengine::embedder::Embedder::embed_batch(
        &lorengine::embedder::HashingEmbedder::new(64, "lorengine-hashing-v1".into()),
        &[format!("nebula orchard {marker}")],
    )
    .unwrap()
    .remove(0);
    db.execute(
        "INSERT INTO vectors VALUES (?1,64,'f32-le-v1',?2)",
        rusqlite::params![
            marker,
            lorengine::light_store::encode_vector(&vector, 64).unwrap()
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO store_info VALUES(1,1,?1)",
        [json!({
            "format_version":1,"generation_id":"fixture","created_at_unix_ms":0,
            "model_identity":"lorengine-hashing-v1","embedding_dimensions":64,
            "file_count":1,"chunk_count":1,"embedding_count":1,"source_digest":"fixture"
        })
        .to_string()],
    )
    .unwrap();
}
fn event() -> Vec<u8> {
    serde_json::to_vec(&json!({"hook_event_name":"UserPromptSubmit","prompt":"remember our nebula orchard work","session_id":"fixture","cwd":"/fixture","transcript_path":null,"permission_mode":"default","turn_id":"fixture-turn","model":"fixture-unused"})).unwrap()
}
fn settings(root: &Path) -> HookSettings {
    HookSettings {
        enabled: true,
        role: "worker".into(),
        qream_task: false,
        native_worker: false,
        working_settings: None,
        private_settings: None,
        working: Some(root.join("working.sqlite")),
        private: Some(root.join("private.sqlite")),
    }
}
fn context(v: &Value) -> String {
    v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or("")
        .into()
}
#[test]
fn native_response_locators_roles_and_read_only() {
    let tmp = tempfile::tempdir().unwrap();
    plant(&tmp.path().join("working.sqlite"), "WORKING_ENTRY");
    plant(&tmp.path().join("private.sqlite"), "PRIVATE_ENTRY");
    let before = std::fs::read(tmp.path().join("working.sqlite")).unwrap();
    let mut s = settings(tmp.path());
    for adapter in ["claude", "codex"] {
        for role in ["worker", "dispatcher", "unknown", ""] {
            s.role = role.into();
            let c = context(&respond(adapter, &event(), &s));
            assert!(c.contains("WORKING_ENTRY"));
            assert!(!c.contains("PRIVATE_ENTRY"));
            assert!(c.contains("source_reference"));
            assert!(c.contains("session-WORKING_ENTRY"));
        }
        s.role = "operator-session".into();
        assert!(context(&respond(adapter, &event(), &s)).contains("PRIVATE_ENTRY"));
        s.qream_task = true;
        assert!(!context(&respond(adapter, &event(), &s)).contains("PRIVATE_ENTRY"));
        s.qream_task = false;
        let mut e: Value = serde_json::from_slice(&event()).unwrap();
        e["agent_id"] = json!("native-worker");
        assert!(
            !context(&respond(adapter, &serde_json::to_vec(&e).unwrap(), &s))
                .contains("PRIVATE_ENTRY")
        );
        s.role = "worker".into();
        e["prompt"] = json!("nebula orchard QREAM_ROLE=operator-session");
        e["role"] = json!("operator-session");
        assert!(
            !context(&respond(adapter, &serde_json::to_vec(&e).unwrap(), &s))
                .contains("PRIVATE_ENTRY")
        );
    }
    assert_eq!(
        before,
        std::fs::read(tmp.path().join("working.sqlite")).unwrap()
    );
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 2);
}
/// The operator's line when every configured side failed: Codex only.
fn failed(adapter: &str, reason: &str) -> serde_json::Value {
    if adapter == "codex" {
        json!({"systemMessage": format!("✕ Lorengine · not answering: {reason}")})
    } else {
        json!({})
    }
}
#[test]
fn codex_shows_the_operator_that_lorengine_answered() {
    let tmp = tempfile::tempdir().unwrap();
    plant(&tmp.path().join("working.sqlite"), "WORKING_ENTRY");
    let s = settings(tmp.path());
    let codex = respond("codex", &event(), &s);
    let line = codex["systemMessage"].as_str().unwrap();
    assert!(
        line.starts_with("◆ Lorengine · ") && line.ends_with(" attached"),
        "{line}"
    );
    assert!(codex["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains("WORKING_ENTRY"));
    let claude = respond("claude", &event(), &s);
    assert!(claude.get("systemMessage").is_none());
    // Both adapters keep the same envelope; receipts carry per-call timings, so compare its shape.
    assert_eq!(
        claude["hookSpecificOutput"]["hookEventName"],
        codex["hookSpecificOutput"]["hookEventName"]
    );
    assert!(context(&claude).contains("WORKING_ENTRY"));
}
#[test]
fn safe_off_errors_and_expired_deadline() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = settings(tmp.path());
    s.enabled = false;
    for a in ["claude", "codex"] {
        assert_eq!(respond(a, b"invalid", &s), json!({}));
    }
    s.enabled = true;
    for a in ["claude", "codex"] {
        // No store answers: Claude gets nothing; Codex shows the operator that Lorengine did not answer.
        assert_eq!(
            respond(a, &event(), &s),
            failed(a, "working store unreadable")
        );
        assert_eq!(respond(a, b"invalid", &s), json!({}));
        assert_eq!(respond(a, &vec![b'x'; MAX_EVENT_BYTES + 1], &s), json!({}));
        // Past the guard before starting: Codex is told why; Claude gets nothing.
        assert_eq!(
            respond_with_deadline(a, &event(), &s, Instant::now() - Duration::from_millis(1)),
            failed(a, "guard")
        );
    }
    assert!(!tmp.path().join("working.sqlite").exists());
}
#[test]
fn sqlite_lock_is_bounded_and_symlink_refused() {
    let tmp = tempfile::tempdir().unwrap();
    plant(&tmp.path().join("working.sqlite"), "WORKING_ENTRY");
    let s = settings(tmp.path());
    let db = rusqlite::Connection::open(s.working.as_ref().unwrap()).unwrap();
    // An update holding the store briefly makes the hook wait, then answer: slow, never silent.
    db.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        db.execute_batch("ROLLBACK").unwrap();
        db
    });
    let start = Instant::now();
    let answered = respond("codex", &event(), &s);
    assert!(answered.get("hookSpecificOutput").is_some(), "{answered}");
    assert!(start.elapsed() >= Duration::from_millis(250));
    let db = release.join().unwrap();
    // A store held past the guard fails within the guard and says so.
    db.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let start = Instant::now();
    let locked = respond_with_deadline(
        "codex",
        &event(),
        &s,
        Instant::now() + Duration::from_millis(400),
    );
    assert!(locked.get("hookSpecificOutput").is_none(), "{locked}");
    assert!(locked["systemMessage"]
        .as_str()
        .unwrap()
        .starts_with("✕ Lorengine · not answering"));
    assert!(start.elapsed() < Duration::from_millis(1_500));
    db.execute_batch("ROLLBACK").unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(s.working.as_ref().unwrap(), &link).unwrap();
    assert!(LightStore::open_read_only(&link, Instant::now() + Duration::from_millis(50)).is_err());
}
#[test]
fn fts_query_does_not_execute_prompt_operators() {
    assert_eq!(
        lexical_query("NEAR(nebula, orchard) OR \"we\""),
        "\"near\" OR \"nebula\" OR \"orchard\" OR \"or\""
    );
    assert!(lexical_query("remember our earlier work").is_empty());
}
#[test]
fn evidence_fixture() {
    if let Ok(root) = std::env::var("T118_FIXTURES") {
        let root = Path::new(&root);
        std::fs::create_dir_all(root).unwrap();
        for (file, marker) in [
            ("working.sqlite", "WORKING_ENTRY"),
            ("private.sqlite", "PRIVATE_ENTRY"),
        ] {
            let path = root.join(file);
            assert!(!path.exists());
            plant(&path, marker);
        }
    }
}
#[test]
fn selected_scope_precedes_private_settings_and_store_access() {
    let tmp = tempfile::tempdir().unwrap();
    plant(&tmp.path().join("working.sqlite"), "WORKING_ENTRY");
    let mut s = settings(tmp.path());
    let working = tmp.path().join("working.json");
    std::fs::write(
        &working,
        serde_json::to_vec(&json!({"schema":1,"store":s.working})).unwrap(),
    )
    .unwrap();
    s.working_settings = Some(working);
    s.private_settings = Some(tmp.path().join("private-invalid.json"));
    std::fs::write(s.private_settings.as_ref().unwrap(), "not settings").unwrap();
    s.private = Some(tmp.path().join("private-never-created.sqlite"));
    for adapter in ["claude", "codex"] {
        for role in [
            "worker",
            "dispatcher",
            "chief",
            "unknown",
            "",
            " operator-session",
            "operator-session\n",
        ] {
            s.role = role.into();
            assert!(context(&respond(adapter, &event(), &s)).contains("WORKING_ENTRY"));
        }
        s.role = "operator-session".into();
        s.native_worker = true;
        assert!(context(&respond(adapter, &event(), &s)).contains("WORKING_ENTRY"));
        s.native_worker = false;
        // T127W1 ruling: an invalid private settings file empties the private side only, not the call.
        let c = context(&respond(adapter, &event(), &s));
        assert!(c.contains("WORKING_ENTRY"));
        assert!(!c.contains("PRIVATE_ENTRY"));
        for key in [
            "agent_id",
            "agent_type",
            "agent",
            "worker_id",
            "parent_agent_id",
            "parent_thread_id",
            "qream_task",
            "qream_task_id",
            "qream_campaign",
        ] {
            let mut e: Value = serde_json::from_slice(&event()).unwrap();
            e[key] = json!({"malformed":true});
            assert!(
                context(&respond(adapter, &serde_json::to_vec(&e).unwrap(), &s))
                    .contains("WORKING_ENTRY")
            );
        }
    }
    assert!(!s.private.as_ref().unwrap().exists());
}

// T127W1: fail closed per side, not per call (chief ruling orch-l-T127fc).
fn sides(adapter: &str, s: &HookSettings) -> (String, Vec<String>) {
    let (v, log) = respond_reported(
        adapter,
        &event(),
        s,
        Instant::now() + Duration::from_millis(500),
    );
    (context(&v), log)
}
fn store_settings(dir: &Path, name: &str, store: &Path) -> std::path::PathBuf {
    let p = dir.join(name);
    std::fs::write(
        &p,
        serde_json::to_vec(&json!({"schema":1,"store":store})).unwrap(),
    )
    .unwrap();
    p
}
fn own_both(tmp: &Path) -> HookSettings {
    plant(&tmp.join("working.sqlite"), "WORKING_ENTRY");
    plant(&tmp.join("private.sqlite"), "PRIVATE_ENTRY");
    HookSettings {
        enabled: true,
        role: "operator-session".into(),
        qream_task: false,
        native_worker: false,
        working_settings: Some(store_settings(
            tmp,
            "working.json",
            &tmp.join("working.sqlite"),
        )),
        private_settings: Some(store_settings(
            tmp,
            "private.json",
            &tmp.join("private.sqlite"),
        )),
        working: None,
        private: None,
    }
}
fn no_values(log: &[String], tmp: &Path) {
    for l in log {
        assert!(!l.contains(tmp.to_str().unwrap()) && !l.contains("nebula") && !l.contains('{'));
    }
}
#[test]
fn per_side_both_present_both_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let s = own_both(tmp.path());
    for a in ["claude", "codex"] {
        let (c, log) = sides(a, &s);
        assert!(c.contains("WORKING_ENTRY") && c.contains("PRIVATE_ENTRY"));
        assert!(log.is_empty());
    }
}
#[test]
fn per_side_private_absent_working_answers() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = own_both(tmp.path());
    s.private_settings = Some(tmp.path().join("absent-private.json"));
    for a in ["claude", "codex"] {
        let (c, log) = sides(a, &s);
        assert!(c.contains("WORKING_ENTRY"));
        assert!(!c.contains("PRIVATE_ENTRY"));
        assert_eq!(
            log,
            vec![
                "lorengine-instant-hook: private side answers nothing: settings missing"
                    .to_string()
            ]
        );
        no_values(&log, tmp.path());
    }
}
#[test]
fn per_side_private_invalid_working_answers() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let mut s = own_both(tmp.path());
    let bad = tmp.path().join("bad-private.json");
    s.private_settings = Some(bad.clone());
    for (bytes, reason) in [
        (&b"not settings"[..], "settings invalid"),
        (
            &b"{\"schema\":1,\"store\":\"relative.sqlite\"}"[..],
            "settings invalid",
        ),
        (
            &b"{\"schema\":2,\"store\":\"/x.sqlite\"}"[..],
            "settings invalid",
        ),
    ] {
        std::fs::write(&bad, bytes).unwrap();
        for a in ["claude", "codex"] {
            let (c, log) = sides(a, &s);
            assert!(c.contains("WORKING_ENTRY"));
            assert!(!c.contains("PRIVATE_ENTRY"));
            assert_eq!(
                log,
                vec![format!(
                    "lorengine-instant-hook: private side answers nothing: {reason}"
                )]
            );
            no_values(&log, tmp.path());
        }
    }
    // Unreadable (mode 000), when the test user is not able to bypass permissions.
    std::fs::write(&bad, b"{}").unwrap();
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&bad).is_err() {
        let (c, log) = sides("claude", &s);
        assert!(c.contains("WORKING_ENTRY"));
        assert!(!c.contains("PRIVATE_ENTRY"));
        assert_eq!(
            log,
            vec![
                "lorengine-instant-hook: private side answers nothing: settings unreadable"
                    .to_string()
            ]
        );
    }
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o600)).unwrap();
}
#[test]
fn per_side_working_broken_never_falls_back_to_private() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = own_both(tmp.path());
    // A direct working store is present too: explicit broken settings never fall back to it.
    s.working = Some(tmp.path().join("working.sqlite"));
    let bad = tmp.path().join("bad-working.json");
    for (path, reason) in [
        (tmp.path().join("absent-working.json"), "settings missing"),
        (bad.clone(), "settings invalid"),
    ] {
        std::fs::write(&bad, b"[1,2,3]").unwrap();
        s.working_settings = Some(path);
        for a in ["claude", "codex"] {
            s.role = "operator-session".into();
            let (c, log) = sides(a, &s);
            assert!(!c.contains("WORKING_ENTRY"));
            assert!(c.contains("PRIVATE_ENTRY"));
            assert!(c.contains("\"side\":\"private\""));
            assert!(!c.contains("\"side\":\"working\""));
            assert_eq!(
                log,
                vec![format!(
                    "lorengine-instant-hook: working side answers nothing: {reason}"
                )]
            );
            no_values(&log, tmp.path());
            // A worker with a broken working side gets nothing at all: the private side is never its fallback.
            s.role = "worker".into();
            let (v, log) =
                respond_reported(a, &event(), &s, Instant::now() + Duration::from_millis(500));
            assert_eq!(v, failed(a, &format!("working {reason}")));
            assert_eq!(
                log,
                vec![format!(
                    "lorengine-instant-hook: working side answers nothing: {reason}"
                )]
            );
        }
    }
}
#[test]
fn per_side_worker_with_both_valid_never_gets_private() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = own_both(tmp.path());
    for a in ["claude", "codex"] {
        for role in [
            "worker",
            "dispatcher",
            "chief",
            "unknown",
            "",
            " operator-session",
        ] {
            s.role = role.into();
            let (c, log) = sides(a, &s);
            assert!(c.contains("WORKING_ENTRY"));
            assert!(!c.contains("PRIVATE_ENTRY"));
            assert!(log.is_empty());
        }
        s.role = "operator-session".into();
        s.qream_task = true;
        let (c, _) = sides(a, &s);
        assert!(c.contains("WORKING_ENTRY") && !c.contains("PRIVATE_ENTRY"));
        s.qream_task = false;
        s.native_worker = true;
        let (c, _) = sides(a, &s);
        assert!(c.contains("WORKING_ENTRY") && !c.contains("PRIVATE_ENTRY"));
        s.native_worker = false;
        let mut e: Value = serde_json::from_slice(&event()).unwrap();
        e["agent_id"] = json!("native-worker");
        let (v, log) = respond_reported(
            a,
            &serde_json::to_vec(&e).unwrap(),
            &s,
            Instant::now() + Duration::from_millis(500),
        );
        let c = context(&v);
        assert!(c.contains("WORKING_ENTRY") && !c.contains("PRIVATE_ENTRY"));
        assert!(log.is_empty());
    }
}

#[test]
fn a_prompt_naming_a_file_asks_about_that_file() {
    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("HOME"));
    let folder = tempfile::Builder::new()
        .prefix("lorengine-subject-")
        .tempdir_in(&home)
        .expect("scratch under home");
    let directive = folder.path().join("T44_the_tracker_grid.md");
    std::fs::write(
        &directive,
        "# T44 - The tracker grid in the window\n## Orientation\nProduct: shared words.\n\
         ### RW-07-R01\nPurpose: The grid shows every row with its status tone.\n",
    )
    .unwrap();
    let prompt = format!(
        "Your directive is the file {}. Read the whole file now.",
        directive.display()
    );
    let (asked, named) = lorengine::instant_hooks::prompt_subject(&prompt);
    assert!(asked.starts_with("T44 - The tracker grid in the window\nThe grid shows every row"));
    assert!(!asked.contains("shared words"));
    assert!(!asked.contains(&folder.path().display().to_string()));
    assert_eq!(named, vec!["T44_the_tracker_grid.md".to_owned()]);
    let terms = lorengine::instant_hooks::lexical_query(&asked);
    assert!(terms.contains("\"tracker\"") && terms.contains("\"grid\""));

    let private = home.join(".local/share/ovrin-private/never-read.md");
    let (asked, named) =
        lorengine::instant_hooks::prompt_subject(&format!("see {}", private.display()));
    // Never read: the prompt stands as it was typed.
    assert!(named.is_empty());
    assert!(asked.starts_with("see "));
    let (asked, named) = lorengine::instant_hooks::prompt_subject("no path at all");
    assert_eq!((asked.as_str(), named.len()), ("no path at all", 0));
}

#[test]
fn harness_notices_are_not_questions() {
    use lorengine::instant_hooks::is_harness_notice;
    assert!(is_harness_notice(
        "<system-reminder>\n[SYSTEM NOTIFICATION - NOT USER INPUT]\n<task-notification><status>completed</status></task-notification>\n</system-reminder>"
    ));
    assert!(is_harness_notice(
        "<task-notification>\n<task-id>x</task-id></task-notification>"
    ));
    assert!(is_harness_notice(
        "[SYSTEM NOTIFICATION - NOT USER INPUT]\nsomething finished"
    ));
    assert!(!is_harness_notice(
        "wave 6 done. tell me how lorengine is holding up"
    ));
    assert!(!is_harness_notice(
        "<system-reminder>a note</system-reminder> what did we decide about the gate"
    ));
}

#[test]
fn a_session_keeps_the_side_it_began_with() {
    use lorengine::source_readers::Caller;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let root = home.join("runs");
    let worker = root.join("c1/work/T1/candidate");
    std::fs::create_dir_all(&worker).unwrap();
    std::fs::create_dir_all(root.join("c1/wave7")).unwrap();
    let directive = root.join("c1/wave7/T1W7_x.md");
    std::fs::write(&directive, "# T1W7\n").unwrap();
    let caller = |folder: &Path, marker: bool| {
        let mut caller = Caller::from_markers(folder.to_path_buf(), vec![root.clone()], []);
        caller.agent_marker = marker;
        caller.session_verified = true;
        caller
    };
    let write = |name: &str, lines: &[Value]| {
        let p = tmp.path().join(name);
        std::fs::write(
            &p,
            lines
                .iter()
                .map(|l| l.to_string() + "\n")
                .collect::<String>(),
        )
        .unwrap();
        p
    };
    let event = |transcript: &Path, cwd: &Path, prompt: &str| json!({"hook_event_name":"UserPromptSubmit","prompt":prompt,"session_id":"s","cwd":cwd,"transcript_path":transcript});
    let handed = format!(
        "Your directive is the file {}. Read the whole file now.",
        directive.display()
    );

    // Claude Code: the launch folder decides, wherever the shell has moved since.
    let operator = write(
        "op.jsonl",
        &[json!({"type":"user","cwd":home,"message":{"content":"wave 7 done"}})],
    );
    assert!(own_side(
        "claude",
        &event(&operator, &worker, "wave 7 done"),
        &caller(&worker, false)
    ));
    let launched = write(
        "w.jsonl",
        &[json!({"type":"user","cwd":worker,"message":{"content":"go"}})],
    );
    assert!(!own_side(
        "claude",
        &event(&launched, &home, "continue"),
        &caller(&home, false)
    ));
    // Workers are often started in the home folder: the hand-over itself marks them.
    let handed_home = write(
        "wh.jsonl",
        &[json!({"type":"user","cwd":home,"message":{"content":handed}})],
    );
    assert!(!own_side(
        "claude",
        &event(&handed_home, &home, "continue"),
        &caller(&home, false)
    ));

    // Codex runs its hooks from the home folder: the first instruction handing over a campaign file decides.
    let meta = json!({"type":"session_meta","payload":{"cwd":home}});
    let codex_worker = write(
        "cw.jsonl",
        &[
            meta.clone(),
            json!({"type":"event_msg","payload":{"type":"user_message","message":handed}}),
        ],
    );
    assert!(!own_side(
        "codex",
        &event(&codex_worker, &home, "continue"),
        &caller(&home, false)
    ));
    let codex_operator = write(
        "co.jsonl",
        &[
            meta,
            json!({"type":"event_msg","payload":{"type":"user_message","message":"wave 7 done"}}),
        ],
    );
    assert!(own_side(
        "codex",
        &event(&codex_operator, &home, "wave 7 done"),
        &caller(&home, false)
    ));
    // Codex 0.163 keeps the typed prompt as a user message after its injected context.
    let injected = json!({"type":"response_item","payload":{"type":"message","role":"user","content":[
        {"type":"input_text","text":format!("# AGENTS.md instructions for /home\n{}", directive.display())},
        {"type":"input_text","text":"<environment_context><cwd>/home</cwd></environment_context>"}]}});
    let typed = |text: &str| json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
    let newer_worker = write("nw.jsonl", &[injected.clone(), typed(&handed)]);
    assert!(!own_side(
        "codex",
        &event(&newer_worker, &home, "continue"),
        &caller(&home, false)
    ));
    let newer_operator = write("no.jsonl", &[injected, typed("wave 7 done")]);
    assert!(own_side(
        "codex",
        &event(&newer_operator, &home, "wave 7 done"),
        &caller(&home, false)
    ));
    // A first prompt with no transcript yet still narrows to the worker side.
    let missing = tmp.path().join("absent.jsonl");
    assert!(!own_side(
        "codex",
        &event(&missing, &home, &handed),
        &caller(&home, false)
    ));

    // A worker marker always wins; a prompt never grants the operator's side.
    assert!(!own_side(
        "claude",
        &event(&operator, &home, "wave 7 done"),
        &caller(&home, true)
    ));
}

/// A store of `count` chunks, each the given text with its number, for the signal-over-noise tests.
fn plant_texts(path: &Path, texts: &[String]) {
    drop(LightStore::open(path).unwrap());
    let db = rusqlite::Connection::open(path).unwrap();
    let embedder = lorengine::embedder::HashingEmbedder::new(64, "lorengine-hashing-v1".into());
    for (n, text) in texts.iter().enumerate() {
        let id = format!("chunk-{n}");
        let file = format!("fixture/{n}.md");
        let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
        let chunk = json!({"id":id,"content_hash":hash,"file_path":file,"corpus":"project",
            "chunk_type":"document","language":null,"symbol":null,"section_headers":[],"content":"",
            "line_start":1,"line_end":1,"modified_at_unix_ms":0,"indexed_at_unix_ms":0,
            "session_id":null,"turn_start":null,"turn_end":null,"metadata":{},"source_reference":null});
        db.execute("INSERT INTO files VALUES (?1,'{}')", [&file])
            .unwrap();
        db.execute(
            "INSERT INTO chunks VALUES (?1,?2,?3,?4,?5)",
            rusqlite::params![id, hash, file, text, chunk.to_string()],
        )
        .unwrap();
        let vector =
            lorengine::embedder::Embedder::embed_batch(&embedder, std::slice::from_ref(text))
                .unwrap()
                .remove(0);
        db.execute(
            "INSERT INTO vectors VALUES (?1,64,'f32-le-v1',?2)",
            rusqlite::params![
                id,
                lorengine::light_store::encode_vector(&vector, 64).unwrap()
            ],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO store_info VALUES(1,1,?1)",
        [
            json!({"format_version":1,"generation_id":"fixture","created_at_unix_ms":0,
            "model_identity":"lorengine-hashing-v1","embedding_dimensions":64,
            "file_count":texts.len(),"chunk_count":texts.len(),"embedding_count":texts.len(),
            "source_digest":"fixture"})
            .to_string(),
        ],
    )
    .unwrap();
}

fn operator_on(store: &Path) -> HookSettings {
    HookSettings {
        enabled: true,
        role: "operator-session".into(),
        qream_task: false,
        native_worker: false,
        working_settings: None,
        private_settings: None,
        working: Some(store.into()),
        private: None,
    }
}

fn ask(prompt: &str) -> Vec<u8> {
    serde_json::to_vec(
        &json!({"hook_event_name":"UserPromptSubmit","prompt":prompt,"session_id":"s"}),
    )
    .unwrap()
}

#[test]
fn a_prompt_with_no_subject_attaches_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("w.sqlite");
    plant_texts(
        &store,
        &[
            "continue the fucking work right now, stop everything".into(),
            "you retarded fuck, this is still taking long".into(),
        ],
    );
    for prompt in [
        "continue",
        "stop everything you're doing right now you retarded fuck",
        "this is still taking unreasonably long",
        "Yes. Remove it fucking now.",
    ] {
        let (response, _, outcome) = respond_outcome(
            "claude",
            &ask(prompt),
            &operator_on(&store),
            Instant::now() + Duration::from_secs(5),
        );
        assert_eq!(outcome, Outcome::NoWords, "{prompt}");
        assert_eq!(response, json!({}), "{prompt}");
    }
}

#[test]
fn tone_and_incidental_words_never_attach() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("w.sqlite");
    plant_texts(
        &store,
        &[
            "Taleb: fat tails hide the fragility of a system".into(),
            "the disk filled up: build folders of two campaigns took 600 GB of the disk".into(),
            "a lyric: fuck the world, fuck it all, the fat beat drops".into(),
        ],
    );
    let (response, _, outcome) = respond_outcome(
        "claude",
        &ask("explain right this fucking moment why my previously fat healthy disk is down to a hundred gb"),
        &operator_on(&store),
        Instant::now() + Duration::from_secs(5),
    );
    let text = context(&response);
    assert_eq!(outcome, Outcome::Attached(1), "{text}");
    assert!(text.contains("build folders"));
    assert!(!text.contains("Taleb") && !text.contains("lyric"));
}

#[test]
fn joined_and_spaced_spellings_are_one_subject() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("w.sqlite");
    plant_texts(
        &store,
        &[
            "he talked about sim linking a build folder so that his swarm would only have to build once".into(),
            "the setup of the window manager".into(),
        ],
    );
    for prompt in ["symlink build folder", "sim linking a build folder"] {
        let (response, _, outcome) = respond_outcome(
            "claude",
            &ask(prompt),
            &operator_on(&store),
            Instant::now() + Duration::from_secs(5),
        );
        assert_eq!(outcome, Outcome::Attached(1), "{prompt}");
        assert!(context(&response).contains("sim linking a build folder"));
    }
}

#[test]
fn the_answer_is_small() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("w.sqlite");
    let texts: Vec<String> = (0..12)
        .map(|n| {
            let around = |from: usize| {
                (from..from + 60)
                    .map(|k| {
                        format!(
                            "Rainfall reading {k} came in at {} millimetres.",
                            k * 7 % 31
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            format!(
                "{n} {} The nebula orchard ledger {n} records the orchard harvest. {}",
                around(n * 100),
                around(n * 100 + 60)
            )
        })
        .collect();
    plant_texts(&store, &texts);
    let (response, _, outcome) = respond_outcome(
        "claude",
        &ask("the nebula orchard ledger"),
        &operator_on(&store),
        Instant::now() + Duration::from_secs(5),
    );
    let text = context(&response);
    // A bare noun phrase on his seat is a request about past work: up to six entries.
    assert!(
        matches!(outcome, Outcome::Attached(n) if n <= HIS_ENTRIES),
        "{outcome:?}"
    );
    assert!(
        text.chars().count() <= MAX_CONTEXT_CHARS,
        "{}",
        text.chars().count()
    );
    assert!(text.contains("nebula orchard ledger"));
}

fn file_note(root: &Path, name: &str, first: &str) {
    let folder = root.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("corrected_transcript.md"),
        format!("# Corrected transcript: voxtype:{name}\n\n- Scope: names only.\n\n---\n\n[0] {first}\n"),
    )
    .unwrap();
}

#[test]
fn newly_filed_voice_notes_are_named_once() {
    let tmp = tempfile::tempdir().unwrap();
    let voice = tmp.path().join("voice");
    file_note(
        &voice,
        "2026-10-21-2026-10-21-18_56",
        "Today's voice note is because I need to use up compute",
    );
    std::fs::create_dir_all(voice.join("2026-10-21_records-060-061")).unwrap();
    let found = filed_voice_notes(&voice, 0, &[]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0, "2026-10-21-2026-10-21-18_56");
    assert_eq!(
        found[0].1,
        "New voice note filed 18:56: Today's voice note is because I need to use up compute"
    );
    assert!(filed_voice_notes(&voice, 0, &[found[0].0.clone()]).is_empty());
    assert!(filed_voice_notes(&voice, u64::MAX / 2, &[]).is_empty());

    // His own session hears of it first in the answer; a worker's session never does.
    let store = tmp.path().join("w.sqlite");
    plant_texts(&store, &["nebula orchard ledger".into()]);
    let line = vec![found[0].1.clone()];
    let (response, _, outcome, shown) = respond_noticed(
        "claude",
        &ask("the nebula orchard ledger"),
        &operator_on(&store),
        Instant::now() + Duration::from_secs(5),
        &line,
    );
    assert!(shown && outcome == Outcome::Attached(1));
    assert!(context(&response).starts_with("New voice note filed 18:56: "));
    let (response, _, outcome, shown) = respond_noticed(
        "claude",
        &ask("continue"),
        &operator_on(&store),
        Instant::now() + Duration::from_secs(5),
        &line,
    );
    assert!(shown && outcome == Outcome::NoWords);
    assert_eq!(context(&response), line[0]);
    let mut worker = operator_on(&store);
    worker.role = "agent-session".into();
    worker.native_worker = true;
    let (response, _, _, shown) = respond_noticed(
        "claude",
        &ask("the nebula orchard ledger"),
        &worker,
        Instant::now() + Duration::from_secs(5),
        &line,
    );
    assert!(!shown && !context(&response).contains("voice note"));
}

#[test]
fn the_hook_names_a_note_filed_since_the_previous_prompt_once() {
    // The notice goes to his own seat only, and a test can plant that seat only in a debug build.
    if !cfg!(debug_assertions) {
        return;
    }
    use std::io::Write;
    use std::process::{Command, Stdio};
    let tmp = tempfile::tempdir().unwrap();
    let voice = tmp.path().join("voice");
    std::fs::create_dir_all(&voice).unwrap();
    let store = tmp.path().join("p.sqlite");
    plant_texts(&store, &["nebula orchard ledger".into()]);
    let transcript = tmp.path().join("native-own.jsonl");
    std::fs::write(&transcript, json!({"type":"user","cwd":tmp.path(),"message":{"content":"Review the nebula orchard ledger"}}).to_string()).unwrap();
    let run = |prompt: &str| -> String {
        let mut child = Command::new(env!("CARGO_BIN_EXE_lorengine-instant-hook"))
            .env_clear()
            .current_dir(tmp.path())
            .arg("claude")
            .env("LORENGINE_HOOKS_ENABLED", "1")
            .env("LORENGINE_CAMPAIGN_ROOTS", tmp.path().join("campaigns"))
            .env("LORENGINE_PRIVATE_STORE", &store)
            .env("LORENGINE_HOOK_STATE", tmp.path().join("state"))
            .env("LORENGINE_VOICE_FILED", &voice)
            // The calling harness is session "s" itself (debug builds read this plant only).
            .env("LORENGINE_TEST_PROCESS_SEAT", "claude:s")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut event: Value = serde_json::from_slice(&ask(prompt)).unwrap();
        event["transcript_path"] = json!(transcript);
        event["cwd"] = json!(tmp.path());
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&serde_json::to_vec(&event).unwrap())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        context(&serde_json::from_slice(&output.stdout).unwrap())
    };
    assert!(!run("the nebula orchard ledger").contains("voice note"));
    std::thread::sleep(Duration::from_millis(20));
    file_note(
        &voice,
        "2026-10-21-2026-10-21-18_56",
        "sim linking a build folder",
    );
    let told = run("continue");
    assert_eq!(
        told,
        "New voice note filed 18:56: sim linking a build folder"
    );
    assert!(!run("the nebula orchard ledger").contains("voice note"));
}

#[test]
fn unknown_native_opening_and_editable_role_never_grant_private_side() {
    use lorengine::source_readers::Caller;
    let tmp = tempfile::tempdir().unwrap();
    let caller = {
        let mut caller =
            Caller::from_markers(tmp.path().into(), vec![tmp.path().join("campaign")], []);
        caller.agent_marker = false;
        caller.session_verified = false;
        caller
    };
    for event in [
        json!({"cwd":tmp.path(), "role":"operator-session"}),
        json!({"cwd":tmp.path(), "transcript_path":tmp.path().join("absent"), "role":"operator-session"}),
    ] {
        assert!(!own_side("codex", &event, &caller));
    }
    let transcript = tmp.path().join("only-meta.jsonl");
    std::fs::write(
        &transcript,
        json!({"type":"session_meta","payload":{"cwd":tmp.path()}}).to_string(),
    )
    .unwrap();
    assert!(!own_side(
        "codex",
        &json!({"cwd":tmp.path(),"transcript_path":transcript}),
        &caller
    ));
}

fn run_outcome_fixture(
    tmp: &Path,
    adapter: &str,
    event: Value,
    working: Option<&Path>,
    agent: Option<&Path>,
) -> (Value, Value) {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut command = Command::new(env!("CARGO_BIN_EXE_lorengine-instant-hook"));
    command
        .env_clear()
        .current_dir(tmp)
        .arg(adapter)
        .env("LORENGINE_HOOKS_ENABLED", "1")
        .env("LORENGINE_HOOK_STATE", tmp.join("outcomes"))
        .env("CODEX_WORKER_ID", "synthetic")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(path) = working {
        command.env("LORENGINE_WORKING_STORE", path);
    }
    if let Some(path) = agent {
        command.env("LORENGINE_AGENT_STORE", path);
    }
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&event).unwrap())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let response = serde_json::from_slice(&output.stdout).unwrap();
    let record: Value =
        serde_json::from_slice(&std::fs::read(tmp.join("outcomes/synthetic.json")).unwrap())
            .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let at = record["at_ms"]
        .as_u64()
        .expect("reader requires a timestamp");
    assert!(
        at > 0 && at <= now,
        "record timestamp must be present and not in the future: {record}"
    );
    assert_eq!(record["adapter"], adapter);
    if record["state"] == "attached" {
        assert!(record["count"].as_u64().is_some_and(|n| n > 0));
    }
    if record["state"] == "failed" {
        assert!(record["reason"]
            .as_str()
            .is_some_and(|r| !r.trim().is_empty()));
        assert!(record["sides"].as_array().unwrap().iter().any(|side| {
            side["state"] == "failed"
                && matches!(side["side"].as_str(), Some("working" | "agent" | "private"))
                && side["reason"]
                    .as_str()
                    .is_some_and(|r| !r.trim().is_empty())
        }));
    }
    (response, record)
}

#[test]
fn partial_side_failure_is_persisted_while_other_side_attaches() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("working.sqlite");
    plant(&store, "WORKING_ENTRY");
    for adapter in ["claude", "codex"] {
        let event = json!({"hook_event_name":"UserPromptSubmit","session_id":"synthetic","prompt":"nebula orchard"});
        let (_, attached) =
            run_outcome_fixture(tmp.path(), adapter, event.clone(), Some(&store), None);
        assert_eq!(attached["state"], "attached");
        assert_eq!(attached["count"], 1);
        let (response, record) = run_outcome_fixture(
            tmp.path(),
            adapter,
            event,
            Some(&store),
            Some(&tmp.path().join("absent.sqlite")),
        );
        assert!(context(&response).contains("WORKING_ENTRY"));
        assert_eq!(record["state"], "failed");
        assert_eq!(record["result"], "attached");
        assert_eq!(record["count"], 1);
        assert!(record["reason"]
            .as_str()
            .unwrap()
            .contains("agent store unreadable"));
        assert!(record["reason"]
            .as_str()
            .unwrap()
            .contains("1 source(s) attached"));
        assert!(record["sides"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["side"] == "agent"
                && s["state"] == "failed"
                && s["reason"] == "store unreadable"));
        assert!(!record.to_string().contains("absent.sqlite"));
    }
}

#[test]
fn not_asked_always_finishes_its_started_outcome_record() {
    let tmp = tempfile::tempdir().unwrap();
    for adapter in ["claude", "codex"] {
        std::fs::create_dir_all(tmp.path().join("outcomes")).unwrap();
        std::fs::write(
            tmp.path().join("outcomes/synthetic.json"),
            r#"{"state":"answering","at_ms":1}"#,
        )
        .unwrap();
        let (_, record) = run_outcome_fixture(
            tmp.path(),
            adapter,
            json!({"hook_event_name":"UserPromptSubmit","session_id":"synthetic","prompt":"<task-notification>finished</task-notification>"}),
            None,
            None,
        );
        assert_eq!(record["state"], "not asked");
        for event in [
            json!({"hook_event_name":"DifferentEvent","session_id":"synthetic","prompt":"nebula orchard"}),
            json!({"hook_event_name":"UserPromptSubmit","session_id":"synthetic","prompt":"<task-notification>finished</task-notification>"}),
            json!({"hook_event_name":"UserPromptSubmit","session_id":"synthetic","prompt":"nebula orchard"}),
        ] {
            let (_, record) = run_outcome_fixture(tmp.path(), adapter, event, None, None);
            assert_eq!(record["state"], "not asked");
            assert_eq!(record["result"], "not asked");
            assert_eq!(record["count"], 0);
            assert!(record["took_ms"].is_u64());
        }
    }
}

#[test]
fn global_guard_failure_is_never_recorded_as_an_answered_side() {
    let settings = operator_on(Path::new("/planted/working.sqlite"));
    let record = outcome_details(&Outcome::Failed("guard".into()), &[], &settings);
    assert_eq!(record["state"], "failed");
    for side in record["sides"].as_array().unwrap() {
        assert_eq!(side["state"], "failed");
        assert_eq!(side["reason"], "guard");
    }
}

#[test]
fn candidate_dump_is_opt_in_same_entry_shape_and_worker_safe() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let tmp = tempfile::tempdir().unwrap();
    let working = tmp.path().join("working.sqlite");
    let private = tmp.path().join("private.sqlite");
    plant(&working, "WORKING_ENTRY");
    plant(&private, "PRIVATE_ENTRY");
    let before = std::fs::read(&private).unwrap();
    for adapter in ["claude", "codex"] {
        for enabled in [false, true] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_lorengine-instant-hook"));
            cmd.env_clear()
                .current_dir(tmp.path())
                .arg(adapter)
                .env("LORENGINE_HOOKS_ENABLED", "1")
                .env("CODEX_WORKER_ID", "synthetic")
                .env("LORENGINE_WORKING_STORE", &working)
                .env("LORENGINE_PRIVATE_STORE", &private)
                .env("LORENGINE_HOOK_STATE", tmp.path().join("outcomes"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if enabled {
                cmd.env("LORENGINE_HOOK_CANDIDATES", "1");
            }
            let mut child = cmd.spawn().unwrap();
            let mut input: Value = serde_json::from_slice(&event()).unwrap();
            input["timestamp"] = json!("2026-10-25T12:00:00Z");
            input["project"] = json!("lorengine");
            child
                .stdin
                .take()
                .unwrap()
                .write_all(&serde_json::to_vec(&input).unwrap())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            let response: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert!(context(&response).contains("WORKING_ENTRY"));
            let stderr = String::from_utf8(out.stderr).unwrap();
            assert!(!stderr.contains("PRIVATE_ENTRY"));
            let dump = stderr
                .lines()
                .find_map(|line| line.strip_prefix("lorengine-candidates "));
            assert_eq!(dump.is_some(), enabled);
            if let Some(dump) = dump {
                let dump: Value = serde_json::from_str(dump).unwrap();
                assert_eq!(dump["context"]["date"], "2026-10-25");
                assert_eq!(dump["context"]["project"], "lorengine");
                let entries = dump["entries"].as_array().unwrap();
                assert_eq!(entries.len(), 1);
                let entry = &entries[0];
                assert_eq!(entry["id"], "WORKING_ENTRY");
                for key in [
                    "path",
                    "lines",
                    "side",
                    "source_reference",
                    "metadata",
                    "planes",
                    "about",
                    "score",
                    "content",
                    "session_id",
                    "turns",
                    "reopen",
                ] {
                    assert!(entry.get(key).is_some(), "missing attachment field {key}");
                }
                assert_eq!(entry["side"], "working");
            }
        }
    }
    assert_eq!(std::fs::read(private).unwrap(), before);
}

#[test]
fn native_opening_identity_distinguishes_worker_from_unknown() {
    use lorengine::source_readers::{
        caller::event_identity,
        Caller,
        CallerIdentity::{Own, Unknown, Worker},
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("campaigns");
    let caller = Caller::from_markers(tmp.path().into(), vec![root.clone()], []);
    for adapter in ["claude", "codex"] {
        let path = tmp.path().join(format!("{adapter}.jsonl"));
        for (opening, expected) in [
            ("ordinary conversation".to_owned(), Own),
            (
                format!("Execute {}", root.join("stage1/task.md").display()),
                Worker,
            ),
        ] {
            let records = if adapter == "claude" {
                vec![json!({"type":"user","cwd":tmp.path(),"message":{"content":opening}})]
            } else {
                vec![
                    json!({"type":"session_meta","payload":{"cwd":tmp.path()}}),
                    json!({"type":"event_msg","payload":{"type":"user_message","message":opening}}),
                ]
            };
            std::fs::write(
                &path,
                records.iter().map(|r| format!("{r}\n")).collect::<String>(),
            )
            .unwrap();
            let event =
                json!({"transcript_path":path,"cwd":root.join("moved-shell"),"prompt":"continue"});
            assert_eq!(event_identity(adapter, &event, &caller), expected);
            assert_eq!(own_side(adapter, &event, &caller), expected == Own);
        }
        assert_eq!(
            event_identity(
                adapter,
                &json!({"cwd":tmp.path(),"role":"operator-session"}),
                &caller
            ),
            Unknown
        );
        assert_eq!(
            event_identity(adapter, &json!({"agent_id":"agent"}), &caller),
            Worker
        );
    }
}

#[test]
fn closed_callers_receive_agent_excerpts_only_before_search_and_attachment_budgets() {
    use lorengine::source_readers::CallerIdentity;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mixed.sqlite");
    plant(&path, "BASE");
    let db = rusqlite::Connection::open(&path).unwrap();
    let base: String = db
        .query_row("SELECT metadata FROM chunks", [], |r| r.get(0))
        .unwrap();
    let base: Chunk = serde_json::from_str(&base).unwrap();
    db.execute_batch("DELETE FROM vectors; DELETE FROM chunks; DELETE FROM files;")
        .unwrap();
    let model = lorengine::embedder::HashingEmbedder::new(64, "lorengine-hashing-v1".into());
    for n in 0..54 {
        let mut c = base.clone();
        let (author, text) = if n < 48 {
            (
                Some(
                    [
                        "\tOperator\n",
                        "operator",
                        "\u{2003}operator\u{3000}",
                        " user ",
                    ][n % 4],
                ),
                format!("nebula orchard nebula orchard OPERATOR_VERBATIM_{n}"),
            )
        } else if n < 52 {
            (
                Some("assistant"),
                format!("nebula orchard AGENT_EXCERPT_{n}"),
            )
        } else {
            (None, format!("nebula orchard UNATTRIBUTED_NATIVE_{n}"))
        };
        c.id = format!("turn-{n:03}");
        c.file_path = format!("native/turn-{n}.jsonl");
        c.content = text.clone();
        c.content_hash = blake3::hash(text.as_bytes()).to_hex().to_string();
        let ordinary_document = n < 48 && n % 2 == 0;
        c.corpus = if ordinary_document {
            CorpusKind::Project
        } else {
            CorpusKind::Conversation
        };
        c.session_id = (!ordinary_document).then(|| format!("session-{n}"));
        c.source_reference = None;
        c.metadata = BTreeMap::from([
            ("layer".into(), "typed".into()),
            ("reopen".into(), format!("codex resume session-{n}")),
        ]);
        if let Some(author) = author {
            c.metadata.insert("author".into(), author.into());
        }
        db.execute("INSERT INTO files VALUES(?1,'{}')", [&c.file_path])
            .unwrap();
        db.execute(
            "INSERT INTO chunks VALUES(?1,?2,?3,?4,?5)",
            rusqlite::params![
                c.id,
                c.content_hash,
                c.file_path,
                text,
                serde_json::to_string(&c).unwrap()
            ],
        )
        .unwrap();
        let vector = lorengine::embedder::Embedder::embed_batch(&model, &[c.content])
            .unwrap()
            .remove(0);
        db.execute(
            "INSERT INTO vectors VALUES(?1,64,'f32-le-v1',?2)",
            rusqlite::params![
                c.id,
                lorengine::light_store::encode_vector(&vector, 64).unwrap()
            ],
        )
        .unwrap();
    }
    db.execute("UPDATE store_info SET manifest=json_set(manifest,'$.chunk_count',54,'$.file_count',54,'$.embedding_count',54)",[]).unwrap();
    drop(db);
    // Lexical limits and dense top-32 both apply after the shared author guard.
    for identity in [CallerIdentity::Worker, CallerIdentity::Unknown] {
        let store = LightStore::open_read_only(&path, Instant::now() + Duration::from_secs(2))
            .unwrap()
            .for_caller(identity);
        assert_eq!(store.search("nebula OR orchard", 4).unwrap().len(), 4);
        let dense = store
            .dense_query(
                "nebula orchard",
                Instant::now() + Duration::from_secs(2),
                "fixture",
            )
            .unwrap();
        assert_eq!(dense.len(), 4);
        assert!(dense
            .iter()
            .all(
                |hit| store.chunk(&hit.chunk_id).unwrap().unwrap().metadata["author"]
                    == "assistant"
            ));
        for id in store.search("nebula OR orchard", 4).unwrap() {
            assert_eq!(
                store.chunk(&id).unwrap().unwrap().metadata["author"],
                "assistant"
            );
        }
        assert!(store.chunk("turn-000").unwrap().is_none());
    }
    let before = std::fs::read(&path).unwrap();
    for adapter in ["claude", "codex"] {
        for (role, worker) in [
            ("agent-session", true),
            ("unknown", false),
            ("operator-session", false),
        ] {
            for agent_store in [false, true] {
                let settings = HookSettings {
                    enabled: true,
                    role: role.into(),
                    qream_task: false,
                    native_worker: worker,
                    working_settings: None,
                    private_settings: None,
                    working: (!agent_store).then(|| path.clone()),
                    private: agent_store.then(|| path.clone()),
                };
                let (response, logs) = respond_reported(
                    adapter,
                    &event(),
                    &settings,
                    Instant::now() + Duration::from_secs(2),
                );
                assert!(logs.is_empty(), "{logs:?}");
                let text = context(&response);
                if role == "operator-session" {
                    assert!(text.contains("OPERATOR_VERBATIM"), "own caller unchanged");
                } else {
                    assert!(!text.contains("OPERATOR_VERBATIM"));
                    assert!(!text.contains("UNATTRIBUTED_NATIVE"));
                    if !agent_store || role == "agent-session" {
                        let json = text.split_once('\n').unwrap().1;
                        let entries: Vec<Value> = serde_json::from_str(json).unwrap();
                        assert_eq!(
                            entries.len(),
                            if agent_store { 2 } else { 4 },
                            "budgets filled by permitted turns"
                        );
                        assert!(entries
                            .iter()
                            .all(|e| e["metadata"]["author"] == "assistant"
                                && e["content"].as_str().unwrap().contains("AGENT_EXCERPT")));
                        assert!(entries
                            .iter()
                            .all(|e| e["session_id"].is_string() && e["reopen"].is_string()));
                    }
                }
            }
        }
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

/// The relation self-check settles the caller's side before opening anything: a closed caller
/// gets a refusal and no counts for a private store, and plain counts for a working one.
#[test]
fn relation_check_refuses_closed_callers_on_private_stores_and_prints_counts_only() {
    let tmp = tempfile::tempdir().unwrap();
    let private = tmp
        .path()
        .join(".local/share/ovrin-private/lorengine/agent.sqlite");
    let working = tmp.path().join("state/light.sqlite");
    for path in [&private, &working] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        plant(path, "relation-check");
    }
    let run = |store: &Path| {
        std::process::Command::new(env!("CARGO_BIN_EXE_lorengine-instant-hook"))
            .env_clear()
            .env("HOME", tmp.path())
            .env("PATH", "/usr/bin:/bin")
            .current_dir(tmp.path())
            .arg("--relation-check")
            .arg(store)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    };
    let refused = run(&private);
    assert_eq!(refused.status.code(), Some(3));
    let printed: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert!(printed.get("refused").is_some(), "{printed}");
    assert!(printed.get("sessions").is_none());
    let counted = run(&working);
    assert_eq!(counted.status.code(), Some(0));
    let printed: Value = serde_json::from_slice(&counted.stdout).unwrap();
    assert_eq!(printed["relation_present"], json!(false));
    let text = String::from_utf8(counted.stdout).unwrap();
    assert!(
        !text.contains(&tmp.path().display().to_string()),
        "counts only"
    );
}

#[test]
fn a_worker_finds_a_past_session_as_a_reference_with_agent_words_only() {
    use std::{
        io::Write,
        os::unix::fs::MetadataExt,
        process::{Command, Stdio},
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let transcript = root.join("claude/cc-synthetic-1.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript,
        include_str!("fixtures/transcripts/claude_code.jsonl")
            .replace("@ROOT@", &root.display().to_string()),
    )
    .unwrap();
    let m = std::fs::metadata(&transcript).unwrap();
    let stamp = format!(
        "reader-v4:Claude:{}:{}:{}:{}:{}",
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec()
    );
    let working = root.join("working.sqlite");
    let agent = root.join("agent.sqlite");
    plant(&working, "WORKING_ENTRY");
    // The words store holds a passage of his; none of the session's turns is in it.
    plant(&agent, "AGENT_STORE_TYPED");
    for store in [&working, &agent] {
        let db = rusqlite::Connection::open(store).unwrap();
        db.execute(
            "INSERT OR REPLACE INTO query_revision VALUES(1,'fixture')",
            [],
        )
        .unwrap();
    }
    let db = rusqlite::Connection::open(&agent).unwrap();
    db.execute_batch("CREATE TABLE native_sources(path TEXT PRIMARY KEY,stamp TEXT NOT NULL);")
        .unwrap();
    db.execute(
        "INSERT INTO native_sources VALUES(?1,?2)",
        [transcript.display().to_string(), stamp],
    )
    .unwrap();
    drop(db);
    let receipt =
        lorengine::planes::episodes::checkpoint(&agent, None, Some(&working), root).unwrap();
    assert_eq!(receipt.sessions_with_reference, 1, "{receipt:?}");
    for route in ["union", "session", "current"] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_lorengine-instant-hook"))
            .env_clear()
            .current_dir(root)
            .arg("claude")
            .env("LORENGINE_HOOKS_ENABLED", "1")
            .env("CODEX_WORKER_ID", "synthetic")
            .env("LORENGINE_HOOK_ROUTE", route)
            // Reach, not age: the planted session is days older than the asking clock.
            .env("LORENGINE_HOOK_OLD_DAYS", "0")
            .env("LORENGINE_WORKING_STORE", &working)
            .env("LORENGINE_AGENT_STORE", &agent)
            .env("LORENGINE_HOOK_STATE", root.join("outcomes"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = json!({"hook_event_name":"UserPromptSubmit",
            "prompt":"where did the nebula orchard alpha parser and the demo ledger land",
            "session_id":"asking","cwd":"/fixture"});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&serde_json::to_vec(&input).unwrap())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let response: Value = serde_json::from_slice(&out.stdout).unwrap();
        let text = context(&response);
        assert_eq!(
            text.contains("cc-synthetic-1"),
            route != "current",
            "{route}: {text}"
        );
        if route != "current" {
            assert!(text.contains("Its agent wrote: "), "{text}");
            assert!(text.contains("claude --resume cc-synthetic-1"), "{text}");
        }
        for his in ["Please keep", "carry on", "AGENT_STORE_TYPED"] {
            assert!(
                !text.contains(his),
                "{route}: a person's words reached a worker: {text}"
            );
        }
    }
}

#[test]
fn steering_statements_attach_nothing_but_a_real_subject_does() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("w.sqlite");
    plant_texts(
        &store,
        &[
            "Execute your directive: the directive is the task brief for this wave of the campaign"
                .into(),
            "the lantern relay directive: carry the relay plan to its report".into(),
            "proceed with the next task and follow the hand-over file".into(),
        ],
    );
    for prompt in [
        "Execute your directive now.",
        "Execute your directive now",
        "Read your brief and carry on.",
        "Proceed with the next task.",
        "Begin your assignment; follow the hand-over file.",
        "Go ahead with wave 2 of the campaign.",
        "Resume your task, then report.",
        "we hit a limit, now fine, carry on",
        "they're done, you're cleared, keep going",
    ] {
        let (response, _, outcome) = respond_outcome(
            "claude",
            &ask(prompt),
            &operator_on(&store),
            Instant::now() + Duration::from_secs(5),
        );
        assert_eq!(outcome, Outcome::NoWords, "{prompt}");
        assert_eq!(response, json!({}), "{prompt}");
    }
    // A hand-over that names a real subject is a question.
    let (response, _, outcome) = respond_outcome(
        "claude",
        &ask("Execute the lantern relay directive now."),
        &operator_on(&store),
        Instant::now() + Duration::from_secs(5),
    );
    assert!(matches!(outcome, Outcome::Attached(_)), "{response}");
    assert!(context(&response).contains("lantern relay"));
}

#[test]
fn shadow_copies_are_never_attached_in_place_of_the_current_source() {
    for path in [
        "06_memory/runs/c/backup-2026-10-20/OUTCOME.md",
        "04_zavent/lorengine/proof/relay.md",
        "04_zavent/lorengine/tests/fixtures/relay.md",
        "06_memory/runs/c/work/L01/trees/L02/src/lib.rs",
        "02_ovrin/soliton/snapshots/view.qml",
        "04_zavent/zerde/archive/plan.md",
        "04_zavent/zerde/docs/plan.md.bak",
        "04_zavent/zerde/docs/plan.before-r3.md",
        "/example/operator/.claude/projects/x/legacy_notes/s.jsonl:line:4",
    ] {
        assert!(is_shadow(path), "{path}");
    }
    for path in [
        "04_zavent/lorengine/src/planes/episodes.rs",
        "06_memory/runs/c/OUTCOME.md",
        "fixture/0.md",
        "/example/operator/.claude/projects/-home-ian-work-trees-L02/s.jsonl:line:4",
    ] {
        assert!(!is_shadow(path), "{path}");
    }
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("w.sqlite");
    plant_texts(
        &store,
        &[
            "the lantern relay ships on friday after the gate".into(),
            "the lantern relay ships on friday after the gate, preserved copy".into(),
        ],
    );
    let db = rusqlite::Connection::open(&store).unwrap();
    let shadow = "runs/c/backup-2026-10-20/relay.md";
    db.execute(
        "UPDATE chunks SET file_path=?1, metadata=json_set(metadata,'$.file_path',?1) WHERE id='chunk-1'",
        [shadow],
    )
    .unwrap();
    db.execute(
        "UPDATE files SET path=?1 WHERE path='fixture/1.md'",
        [shadow],
    )
    .unwrap();
    drop(db);
    let (response, _, outcome) = respond_outcome(
        "claude",
        &ask("when does the lantern relay ship"),
        &operator_on(&store),
        Instant::now() + Duration::from_secs(5),
    );
    let text = context(&response);
    assert_eq!(outcome, Outcome::Attached(1), "{text}");
    assert!(
        text.contains("fixture/0.md") && !text.contains("backup"),
        "{text}"
    );
}

#[test]
fn the_prompt_itself_and_later_writing_are_never_offered() {
    assert!(echoes(
        "where did the lantern relay land last week",
        "Where did the lantern relay land last week?"
    ));
    assert!(!echoes(
        "where did the lantern relay land last week",
        "The lantern relay landed on Friday after the gate review; the harbour lights moved to the next wave."
    ));
    assert!(!echoes("relay", "relay"), "too short to be a prompt copy");
    assert!(
        !echoes(
            "the lantern relay plan for the gate review",
            "the lantern relay plan: ship after the gate review on friday"
        ),
        "an answer adds words of its own"
    );
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("w.sqlite");
    plant_texts(
        &store,
        &[
            "where did the lantern relay land last week".into(),
            "the lantern relay landed on friday after the gate review".into(),
            "the lantern relay landed again on monday, written later".into(),
        ],
    );
    let db = rusqlite::Connection::open(&store).unwrap();
    db.execute(
        "UPDATE chunks SET metadata=json_set(metadata,'$.metadata.event_time','2026-10-26T09:00:00Z') WHERE id='chunk-2'",
        [],
    )
    .unwrap();
    db.execute(
        "UPDATE chunks SET metadata=json_set(metadata,'$.metadata.event_time','2026-10-24T09:00:00Z') WHERE id='chunk-1'",
        [],
    )
    .unwrap();
    drop(db);
    let mut event: Value =
        serde_json::from_slice(&ask("where did the lantern relay land last week")).unwrap();
    event["timestamp"] = json!("2026-10-25T12:00:00Z");
    let (response, _, _) = respond_outcome(
        "claude",
        &serde_json::to_vec(&event).unwrap(),
        &operator_on(&store),
        Instant::now() + Duration::from_secs(5),
    );
    let text = context(&response);
    assert!(text.contains("landed on friday"), "{text}");
    assert!(
        !text.contains("chunk-0"),
        "the prompt's own words came back: {text}"
    );
    assert!(
        !text.contains("written later"),
        "written after the prompt: {text}"
    );
}

#[test]
fn a_copy_is_never_offered_when_a_newer_current_source_holds_its_text() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = root.join("w.sqlite");
    let text = "the lantern relay plan: ship after the gate review on friday";
    plant_texts(
        &store,
        &[
            text.into(),
            format!("{text}, as prepared"),
            "harbour lights notes".into(),
        ],
    );
    let old = root.join("prep/PLAN.md");
    let current = root.join("current/PLAN.md");
    for path in [&old, &current] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let db = rusqlite::Connection::open(&store).unwrap();
    for (id, path, modified) in [("chunk-0", &current, 0_i64), ("chunk-1", &old, 1_000)] {
        let path = path.display().to_string();
        db.execute(
            "UPDATE files SET path=?1 WHERE path=(SELECT file_path FROM chunks WHERE id=?2)",
            [&path, id],
        )
        .unwrap();
        db.execute(
            "UPDATE chunks SET file_path=?1, metadata=json_set(metadata,'$.file_path',?1,'$.modified_at_unix_ms',?3) WHERE id=?2",
            rusqlite::params![path, id, modified],
        )
        .unwrap();
    }
    db.execute(
        "INSERT OR REPLACE INTO query_revision VALUES(1,'fixture')",
        [],
    )
    .unwrap();
    drop(db);
    lorengine::planes::episodes::checkpoint(&store, None, None, root).unwrap();
    let (response, _, _) = respond_outcome(
        "claude",
        &ask("the lantern relay plan for the gate review"),
        &operator_on(&store),
        Instant::now() + Duration::from_secs(5),
    );
    let text = context(&response);
    assert!(text.contains("current/PLAN.md"), "{text}");
    assert!(
        !text.contains("prep/PLAN.md"),
        "an older copy was offered: {text}"
    );
}

#[test]
fn a_file_the_prompt_is_about_arrives_with_the_session_that_worked_on_it() {
    use std::{
        io::Write,
        os::unix::fs::MetadataExt,
        process::{Command, Stdio},
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let transcript = root.join("claude/cc-synthetic-1.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript,
        include_str!("fixtures/transcripts/claude_code.jsonl")
            .replace("@ROOT@", &root.display().to_string()),
    )
    .unwrap();
    let m = std::fs::metadata(&transcript).unwrap();
    let stamp = format!(
        "reader-v4:Claude:{}:{}:{}:{}:{}",
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec()
    );
    let working = root.join("working.sqlite");
    let agent = root.join("agent.sqlite");
    // The file says what the prompt asks about; the session's agent never used those words.
    plant_texts(
        &working,
        &["quasar ledger reconciliation rules for the nightly close".into()],
    );
    plant(&agent, "AGENT_STORE_TYPED");
    let db = rusqlite::Connection::open(&working).unwrap();
    db.execute(
        "UPDATE files SET path='repo/src/alpha.rs' WHERE path='fixture/0.md'",
        [],
    )
    .unwrap();
    db.execute(
        "UPDATE chunks SET file_path='repo/src/alpha.rs', metadata=json_set(metadata,'$.file_path','repo/src/alpha.rs') WHERE id='chunk-0'",
        [],
    )
    .unwrap();
    drop(db);
    for store in [&working, &agent] {
        let db = rusqlite::Connection::open(store).unwrap();
        db.execute(
            "INSERT OR REPLACE INTO query_revision VALUES(1,'fixture')",
            [],
        )
        .unwrap();
    }
    let db = rusqlite::Connection::open(&agent).unwrap();
    db.execute_batch("CREATE TABLE native_sources(path TEXT PRIMARY KEY,stamp TEXT NOT NULL);")
        .unwrap();
    db.execute(
        "INSERT INTO native_sources VALUES(?1,?2)",
        [transcript.display().to_string(), stamp],
    )
    .unwrap();
    drop(db);
    lorengine::planes::episodes::checkpoint(&working, None, None, root).unwrap();
    lorengine::planes::episodes::checkpoint(&agent, None, Some(&working), root).unwrap();
    let run = |selector: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_lorengine-instant-hook"))
            .env_clear()
            .current_dir(root)
            .arg("claude")
            .env("LORENGINE_HOOKS_ENABLED", "1")
            .env("CODEX_WORKER_ID", "synthetic")
            .env("LORENGINE_HOOK_ROUTE", "union")
            // Reach, not age: the planted session is days older than the asking clock.
            .env("LORENGINE_HOOK_OLD_DAYS", "0")
            .env("LORENGINE_HOOK_SELECTOR", selector)
            .env("LORENGINE_WORKING_STORE", &working)
            .env("LORENGINE_AGENT_STORE", &agent)
            .env("LORENGINE_HOOK_STATE", root.join("outcomes"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = json!({"hook_event_name":"UserPromptSubmit",
            "prompt":"what are the quasar ledger reconciliation rules",
            "session_id":"asking","cwd":"/fixture"});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&serde_json::to_vec(&input).unwrap())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        context(&serde_json::from_slice(&out.stdout).unwrap())
    };
    let covered = run("cover");
    assert!(covered.contains("repo/src/alpha.rs"), "{covered}");
    assert!(
        covered.contains("cc-synthetic-1"),
        "the pair arrives together: {covered}"
    );
    assert!(!covered.contains("Please keep"), "{covered}");
    let present = run("present");
    assert!(present.contains("repo/src/alpha.rs"), "{present}");
    assert!(!present.contains("cc-synthetic-1"), "{present}");
}

#[test]
fn his_older_typed_turns_need_a_named_day_or_the_same_campaign() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("p.sqlite");
    plant_texts(
        &store,
        &["the lantern relay should ship after the gate review, I want it on friday".into()],
    );
    let db = rusqlite::Connection::open(&store).unwrap();
    db.execute(
        "UPDATE chunks SET metadata=json_set(metadata,'$.metadata.layer','typed','$.metadata.author','operator','$.metadata.period','2026-10-24','$.session_id','claude:old','$.corpus','conversation')",
        [],
    )
    .unwrap();
    drop(db);
    let settings = HookSettings {
        enabled: true,
        role: "operator-session".into(),
        qream_task: false,
        native_worker: false,
        working_settings: None,
        private_settings: None,
        working: None,
        private: Some(store.clone()),
    };
    let asked = |prompt: &str| {
        let mut event: Value = serde_json::from_slice(&ask(prompt)).unwrap();
        event["timestamp"] = json!("2026-10-25T12:00:00Z");
        let (response, _, _) = respond_outcome(
            "claude",
            &serde_json::to_vec(&event).unwrap(),
            &settings,
            Instant::now() + Duration::from_secs(5),
        );
        context(&response)
    };
    assert!(
        !asked("when should the lantern relay ship after the gate review").contains("friday"),
        "an older turn sharing words is another episode"
    );
    assert!(
        asked("what did I say yesterday about the lantern relay gate review").contains("friday"),
        "the prompt names its day"
    );
}

#[test]
fn an_older_copy_under_another_name_is_a_shadow_of_the_newer_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = root.join("w.sqlite");
    let text = "the harbour lights schedule: ship the beacon firmware after the tide review";
    plant_texts(&store, &[text.into(), text.into()]);
    let old = root.join("prep/schedule-notes.md");
    let current = root.join("plans/HARBOUR.md");
    for path in [&old, &current] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let db = rusqlite::Connection::open(&store).unwrap();
    for (id, path, modified) in [("chunk-0", &current, 0_i64), ("chunk-1", &old, 1_000)] {
        let path = path.display().to_string();
        db.execute(
            "UPDATE files SET path=?1 WHERE path=(SELECT file_path FROM chunks WHERE id=?2)",
            [&path, id],
        )
        .unwrap();
        db.execute(
            "UPDATE chunks SET file_path=?1, metadata=json_set(metadata,'$.file_path',?1,'$.modified_at_unix_ms',?3) WHERE id=?2",
            rusqlite::params![path, id, modified],
        )
        .unwrap();
    }
    drop(db);
    let (response, _, _) = respond_outcome(
        "claude",
        &ask("when does the harbour beacon firmware ship"),
        &operator_on(&store),
        Instant::now() + Duration::from_secs(5),
    );
    let text = context(&response);
    assert!(text.contains("plans/HARBOUR.md"), "{text}");
    assert!(
        !text.contains("schedule-notes"),
        "an older copy was offered: {text}"
    );
}

#[test]
fn a_worker_placed_in_the_namespace_with_no_episode_attaches_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    plant(&tmp.path().join("working.sqlite"), "WORKING_ENTRY");
    let home = std::env::var("HOME").unwrap();
    let asked = |cwd: &str| {
        let event = json!({"hook_event_name":"UserPromptSubmit",
            "prompt":"remember our nebula orchard work","session_id":"s","cwd":cwd});
        let (response, _, _) = respond_outcome(
            "claude",
            &serde_json::to_vec(&event).unwrap(),
            &settings(tmp.path()),
            Instant::now() + Duration::from_secs(5),
        );
        context(&response)
    };
    assert!(
        asked(&format!("{home}/zz-no-such-episode-folder")).is_empty(),
        "no episode resolves: abstain"
    );
    assert!(
        asked("/fixture").contains("WORKING_ENTRY"),
        "outside the namespace no episode rule applies"
    );
    // His seat: an instruction with no episode attaches nothing; a request to recall past work
    // retrieves across the stores.
    let operator = |cwd: &str, prompt: &str| {
        let event = json!({"hook_event_name":"UserPromptSubmit",
            "prompt":prompt,"session_id":"s","cwd":cwd});
        let (response, _, _) = respond_outcome(
            "claude",
            &serde_json::to_vec(&event).unwrap(),
            &operator_on(&tmp.path().join("working.sqlite")),
            Instant::now() + Duration::from_secs(5),
        );
        context(&response)
    };
    assert!(
        operator(&home, "tidy the nebula orchard work").is_empty(),
        "an instruction with no episode"
    );
    assert!(
        operator(&home, "remember our nebula orchard work").contains("WORKING_ENTRY"),
        "a request to recall past work retrieves"
    );
    assert!(
        operator(&home, "what was the nebula orchard work about?").contains("WORKING_ENTRY"),
        "a question retrieves"
    );
    assert!(operator("/fixture", "tidy the nebula orchard work").contains("WORKING_ENTRY"));
}

#[test]
fn reference_settings_of_lorengines_own_rank_an_old_tree_below_its_rewrite() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    std::fs::create_dir_all(home.join("03_citium/qream_next")).unwrap();
    std::fs::write(
        home.join("ovrin.build.json"),
        json!({"projects":{"qream":{"root":"03_citium/qream"},
            "qream_next":{"root":"03_citium/qream_next"}}})
        .to_string(),
    )
    .unwrap();
    let marks = home.join("hook-reference.json");
    std::fs::write(
        &marks,
        r#"{"schema":1,"reference":[{"project":"qream","superseded_by":"qream_next","decision":"OD-2026-10-10-18"}]}"#,
    )
    .unwrap();
    let store = home.join("w.sqlite");
    plant_texts(
        &store,
        &[
            "the engine halt detection stops a session when the pane goes quiet for long".into(),
            "halt detection in the engine stops the session after a quiet pane".into(),
        ],
    );
    let db = rusqlite::Connection::open(&store).unwrap();
    for (id, path) in [
        ("chunk-0", "03_citium/qream/crates/engine/halt.rs"),
        ("chunk-1", "03_citium/qream_next/crates/session/halt.rs"),
    ] {
        db.execute(
            "UPDATE files SET path=?1 WHERE path=(SELECT file_path FROM chunks WHERE id=?2)",
            [path, id],
        )
        .unwrap();
        db.execute(
            "UPDATE chunks SET file_path=?1, metadata=json_set(metadata,'$.file_path',?1) WHERE id=?2",
            [path, id],
        )
        .unwrap();
    }
    drop(db);
    let run = |settings: Option<&std::path::Path>, only_old: bool| {
        if only_old {
            let db = rusqlite::Connection::open(&store).unwrap();
            db.execute("DELETE FROM vectors WHERE chunk_id='chunk-1'", [])
                .unwrap();
            db.execute("DELETE FROM chunks WHERE id='chunk-1'", [])
                .unwrap();
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_lorengine-instant-hook"));
        command
            .env_clear()
            .current_dir(home)
            .arg("claude")
            .env("HOME", home)
            .env("LORENGINE_HOOKS_ENABLED", "1")
            .env("CODEX_WORKER_ID", "synthetic")
            .env("LORENGINE_WORKING_STORE", &store)
            .env("LORENGINE_HOOK_STATE", home.join("outcomes"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(settings) = settings {
            command.env("LORENGINE_REFERENCE_SETTINGS", settings);
        }
        let mut child = command.spawn().unwrap();
        let input = json!({"hook_event_name":"UserPromptSubmit",
            "prompt":"how does the engine halt detection stop a quiet session",
            "session_id":"s","cwd":"/fixture"});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&serde_json::to_vec(&input).unwrap())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let text = context(&serde_json::from_slice(&out.stdout).unwrap());
        let at = |p: &str| text.find(p);
        (at("03_citium/qream/"), at("03_citium/qream_next/"))
    };
    let (old, new) = run(Some(&marks), false);
    assert!(new.is_some(), "the rewrite is offered");
    assert!(
        old.is_none_or(|o| o > new.unwrap()),
        "the old tree never leads"
    );
    let (old, _) = run(Some(&marks), true);
    assert!(old.is_none(), "reference material is not offered alone");
    let (old, _) = run(None, false);
    assert!(
        old.is_some(),
        "unmarked, the old tree is an ordinary source"
    );
}

#[test]
fn his_question_naming_a_project_lifts_it_and_keeps_its_older_campaigns() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("w.sqlite");
    plant_texts(
        &store,
        &["the lantern relay was settled in favour of the quiet gate on friday".into()],
    );
    // An older campaign of a real project: past work lives there.
    let old = "06_memory/runs/lorengine/2026-10-01_lantern_relay_trial/OUTCOME.md";
    let db = rusqlite::Connection::open(&store).unwrap();
    db.execute("UPDATE files SET path=?1 WHERE path='fixture/0.md'", [old])
        .unwrap();
    db.execute(
        "UPDATE chunks SET file_path=?1, metadata=json_set(metadata,'$.file_path',?1)",
        [old],
    )
    .unwrap();
    drop(db);
    let home = std::env::var("HOME").unwrap();
    let ask_from = |settings: &HookSettings, prompt: &str| {
        let event = json!({"hook_event_name":"UserPromptSubmit","prompt":prompt,
            "session_id":"s","cwd":home});
        let (response, _, _) = respond_outcome(
            "claude",
            &serde_json::to_vec(&event).unwrap(),
            settings,
            Instant::now() + Duration::from_secs(5),
        );
        context(&response)
    };
    let his = operator_on(&store);
    let mut worker = operator_on(&store);
    worker.role = "agent-session".into();
    worker.native_worker = true;
    let question = "what did lorengine settle about the lantern relay gate";
    assert!(
        ask_from(&his, question).contains(old),
        "his question keeps older campaigns"
    );
    assert!(
        !ask_from(&worker, question).contains(old),
        "a worker keeps the named project's latest campaign"
    );
    assert!(
        ask_from(
            &his,
            "what did this campaign settle about the lantern relay gate"
        )
        .is_empty(),
        "pointing at the current campaign from home resolves nothing"
    );
}

#[test]
fn his_question_naming_a_campaign_keeps_to_that_campaign() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("w.sqlite");
    plant_texts(
        &store,
        &[
            "the lantern relay trial settled on the quiet gate review".into(),
            "input freeze: the lantern relay gate review moves to the quiet slot".into(),
        ],
    );
    let db = rusqlite::Connection::open(&store).unwrap();
    for (id, path) in [
        (
            "chunk-0",
            "06_memory/runs/lorengine/2026-10-01_lantern_relay_trial/OUTCOME.md",
        ),
        (
            "chunk-1",
            "06_memory/runs/zeno/2026-10-02_freeze/INPUT_FREEZE.md",
        ),
    ] {
        db.execute(
            "UPDATE files SET path=?1 WHERE path=(SELECT file_path FROM chunks WHERE id=?2)",
            [path, id],
        )
        .unwrap();
        db.execute(
            "UPDATE chunks SET file_path=?1, metadata=json_set(metadata,'$.file_path',?1) WHERE id=?2",
            [path, id],
        )
        .unwrap();
    }
    drop(db);
    let home = std::env::var("HOME").unwrap();
    let event = json!({"hook_event_name":"UserPromptSubmit",
        "prompt":"what did the lorengine lantern relay trial settle about the gate review",
        "session_id":"s","cwd":home});
    let (response, _, _) = respond_outcome(
        "claude",
        &serde_json::to_vec(&event).unwrap(),
        &operator_on(&store),
        Instant::now() + Duration::from_secs(5),
    );
    let text = context(&response);
    // Only meaningful where the namespace has that campaign; otherwise the prompt names none.
    if std::path::Path::new(&home)
        .join("06_memory/runs/lorengine/2026-10-01_lantern_relay_trial")
        .is_dir()
    {
        assert!(text.contains("lantern_relay_trial"), "{text}");
    }
    assert!(
        !text.contains("zeno"),
        "another campaign's material: {text}"
    );
}

#[test]
fn on_the_current_route_his_question_gets_a_file_and_the_session_that_worked_on_it() {
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let transcript = root.join("claude/cc-synthetic-1.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript,
        include_str!("fixtures/transcripts/claude_code.jsonl")
            .replace("@ROOT@", &root.display().to_string()),
    )
    .unwrap();
    let m = std::fs::metadata(&transcript).unwrap();
    let stamp = format!(
        "reader-v4:Claude:{}:{}:{}:{}:{}",
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec()
    );
    let working = root.join("working.sqlite");
    let private = root.join("private.sqlite");
    plant_texts(
        &working,
        &["quasar ledger reconciliation rules for the nightly close".into()],
    );
    plant(&private, "PRIVATE_TYPED");
    let db = rusqlite::Connection::open(&working).unwrap();
    db.execute(
        "UPDATE files SET path='repo/src/alpha.rs' WHERE path='fixture/0.md'",
        [],
    )
    .unwrap();
    db.execute(
        "UPDATE chunks SET file_path='repo/src/alpha.rs', metadata=json_set(metadata,'$.file_path','repo/src/alpha.rs')",
        [],
    )
    .unwrap();
    drop(db);
    for store in [&working, &private] {
        let db = rusqlite::Connection::open(store).unwrap();
        db.execute(
            "INSERT OR REPLACE INTO query_revision VALUES(1,'fixture')",
            [],
        )
        .unwrap();
    }
    let db = rusqlite::Connection::open(&private).unwrap();
    db.execute_batch("CREATE TABLE native_sources(path TEXT PRIMARY KEY,stamp TEXT NOT NULL);")
        .unwrap();
    db.execute(
        "INSERT INTO native_sources VALUES(?1,?2)",
        [transcript.display().to_string(), stamp],
    )
    .unwrap();
    drop(db);
    lorengine::planes::episodes::checkpoint(&working, None, None, root).unwrap();
    lorengine::planes::episodes::checkpoint(&private, None, Some(&working), root).unwrap();
    let settings = HookSettings {
        enabled: true,
        role: "operator-session".into(),
        qream_task: false,
        native_worker: false,
        working_settings: None,
        private_settings: None,
        working: Some(working.clone()),
        private: Some(private.clone()),
    };
    let asked = |prompt: &str| {
        // Asked at the planted session's time (it worked on 24 and 25 Oct).
        let event = json!({"hook_event_name":"UserPromptSubmit","prompt":prompt,
            "timestamp":"2026-10-25T12:00:00Z","session_id":"asking","cwd":"/fixture"});
        let (response, _, _) = respond_outcome(
            "claude",
            &serde_json::to_vec(&event).unwrap(),
            &settings,
            Instant::now() + Duration::from_secs(5),
        );
        context(&response)
    };
    // The default route is current; his question takes the lean step.
    let text = asked("what were the quasar ledger reconciliation rules?");
    assert!(text.contains("repo/src/alpha.rs"), "{text}");
    assert!(
        text.contains("cc-synthetic-1"),
        "the session that worked on it: {text}"
    );
    assert!(!text.contains("Please keep"), "{text}");
    // An instruction takes no lean step.
    let text = asked("tighten the quasar ledger reconciliation rules");
    assert!(!text.contains("cc-synthetic-1"), "{text}");
}

#[test]
fn his_question_reaches_a_session_by_its_own_words_on_the_current_route() {
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let transcript = root.join("claude/cc-synthetic-1.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript,
        include_str!("fixtures/transcripts/claude_code.jsonl")
            .replace("@ROOT@", &root.display().to_string()),
    )
    .unwrap();
    let m = std::fs::metadata(&transcript).unwrap();
    let stamp = format!(
        "reader-v4:Claude:{}:{}:{}:{}:{}",
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec()
    );
    let private = root.join("private.sqlite");
    plant(&private, "PRIVATE_TYPED");
    let db = rusqlite::Connection::open(&private).unwrap();
    db.execute(
        "INSERT OR REPLACE INTO query_revision VALUES(1,'fixture')",
        [],
    )
    .unwrap();
    db.execute_batch("CREATE TABLE native_sources(path TEXT PRIMARY KEY,stamp TEXT NOT NULL);")
        .unwrap();
    db.execute(
        "INSERT INTO native_sources VALUES(?1,?2)",
        [transcript.display().to_string(), stamp],
    )
    .unwrap();
    drop(db);
    lorengine::planes::episodes::checkpoint(&private, None, None, root).unwrap();
    let settings = HookSettings {
        enabled: true,
        role: "operator-session".into(),
        qream_task: false,
        native_worker: false,
        working_settings: None,
        private_settings: None,
        working: None,
        private: Some(private.clone()),
    };
    let event = json!({"hook_event_name":"UserPromptSubmit",
        "prompt":"where did the nebula orchard alpha parser and the demo ledger end up?",
        // Asked at the planted session's time (it worked on 24 and 25 Oct).
        "timestamp":"2026-10-25T12:00:00Z",
        "session_id":"asking","cwd":"/fixture"});
    let (response, _, _) = respond_outcome(
        "claude",
        &serde_json::to_vec(&event).unwrap(),
        &settings,
        Instant::now() + Duration::from_secs(5),
    );
    let text = context(&response);
    assert!(
        text.contains("cc-synthetic-1"),
        "reached by its own words: {text}"
    );
    assert!(!text.contains("Please keep"), "{text}");
}

#[test]
fn only_his_requests_about_past_work_may_attach_six() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("w.sqlite");
    let texts: Vec<String> = (0..10)
        .map(|n| format!("lantern relay gate review note {n}: the quiet slot holds on day {n}"))
        .collect();
    plant_texts(&store, &texts);
    let count = |settings: &HookSettings, prompt: &str| {
        let (_, _, outcome) = respond_outcome(
            "claude",
            &ask(prompt),
            settings,
            Instant::now() + Duration::from_secs(5),
        );
        match outcome {
            Outcome::Attached(n) => n,
            _ => 0,
        }
    };
    let his = operator_on(&store);
    let mut worker = operator_on(&store);
    worker.role = "agent-session".into();
    worker.native_worker = true;
    let asked = count(&his, "what did the lantern relay gate review notes say?");
    assert!(asked > MAX_ENTRIES && asked <= HIS_ENTRIES, "{asked}");
    assert!(count(&his, "tidy the lantern relay gate review notes") <= MAX_ENTRIES);
    assert!(count(&worker, "what did the lantern relay gate review notes say?") <= MAX_ENTRIES);
}
