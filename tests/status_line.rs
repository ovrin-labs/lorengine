//! End-to-end status-line contract over an isolated metadata store.
use lorengine::{light_store::LightStore, types::*};
use rusqlite::Connection;
use serde_json::json;
use std::collections::BTreeMap;
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};
use tempfile::TempDir;

// Recorded from the installed Claude Code 2.1.302 payload schema; fixture values.
const INPUT: &str = r#"{"session_id":"fixture-session","cwd":"/fixture/project","model":{"id":"claude-opus-4-6","display_name":"Opus 4.6"},"workspace":{"current_dir":"/fixture/project","project_dir":"/fixture/project"}}"#;

fn run(dir: &Path, input: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_lorengine-status"))
        .env("LORENGINE_WORKING_STORE", dir.join("store.sqlite"))
        .env("LORENGINE_OFF_LOCK", dir.join("off.lock"))
        .env("LORENGINE_HOOK_STATE", dir.join("hooks"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    String::from_utf8(output.stdout).unwrap()
}
fn fixture(dir: &Path, healthy: bool) {
    let db = Connection::open(dir.join("store.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE store_info(singleton INTEGER PRIMARY KEY, version INTEGER, manifest TEXT);",
    )
    .unwrap();
    if healthy {
        let manifest = serde_json::json!({"format_version":1,"generation_id":"fixture-checkpoint", "created_at_unix_ms":(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 - 60_000),"model_identity":"fixture","embedding_dimensions":1,"file_count":1,"chunk_count":1,"embedding_count":1,"source_digest":"fixture"});
        db.execute(
            "INSERT INTO store_info VALUES(1,1,?1)",
            [manifest.to_string()],
        )
        .unwrap();
    }
}
#[test]
fn healthy_index_alone_is_never_green_and_reads_nothing_else() {
    let dir = TempDir::new().unwrap();
    fixture(dir.path(), true);
    let before = std::fs::read(dir.path().join("store.sqlite")).unwrap();
    assert_eq!(
        run(dir.path(), INPUT),
        "Opus 4.6 · \x1b[33m◇ Lorengine no prompt yet\x1b[0m\n"
    );
    assert_eq!(
        before,
        std::fs::read(dir.path().join("store.sqlite")).unwrap()
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}
#[test]
fn full_line_names_session_start_and_context_in_order() {
    let dir = TempDir::new().unwrap();
    fixture(dir.path(), true);
    let transcript = dir.path().join("session.jsonl");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // A header line without a timestamp, then the first timed line; the later one is never the start.
    let first = time::OffsetDateTime::from_unix_timestamp(now as i64 - 120).unwrap();
    let stamp = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z",
        first.year(),
        first.month() as u8,
        first.day(),
        first.hour(),
        first.minute(),
        first.second()
    );
    std::fs::write(
        &transcript,
        format!(
            "{{\"type\":\"mode\"}}\n{{\"timestamp\":\"{stamp}\"}}\n{{\"timestamp\":\"2030-01-01T00:00:00.000Z\"}}\n"
        ),
    )
    .unwrap();
    let input = serde_json::json!({
        "model": {"display_name": "Opus 5.5"},
        "session_name": "Namespace review",
        "transcript_path": transcript,
        "context_window": {"used_percentage": 38.4}
    })
    .to_string();
    let line = run(dir.path(), &input);
    let parts: Vec<&str> = line.trim_end().split(" · ").collect();
    assert_eq!(parts.len(), 5, "{line}");
    assert_eq!(parts[0], "Opus 5.5");
    assert_eq!(parts[1], "Namespace review");
    let clock = parts[2].strip_prefix("started ").unwrap();
    assert!(
        clock.len() == 5
            && clock.as_bytes()[2] == b':'
            && clock.replace(':', "").chars().all(|c| c.is_ascii_digit()),
        "{line}"
    );
    assert_eq!(parts[3], "context \x1b[32m▓▓▓▓\x1b[0m░░░░░░ 38%");
    assert_eq!(parts[4], "\x1b[33m◇ Lorengine no prompt yet\x1b[0m");
}
fn hook_record(dir: &Path, value: serde_json::Value) {
    std::fs::create_dir_all(dir.join("hooks")).unwrap();
    std::fs::write(dir.join("hooks/fixture-session.json"), value.to_string()).unwrap();
}
#[test]
fn the_mark_follows_what_the_hook_did_for_this_session() {
    let dir = TempDir::new().unwrap();
    fixture(dir.path(), true);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    hook_record(
        dir.path(),
        serde_json::json!({"state":"attached","count":4,"at_ms":now}),
    );
    assert_eq!(
        run(dir.path(), INPUT),
        "Opus 4.6 · \x1b[32m◆ Lorengine 4 attached\x1b[0m\n"
    );
    hook_record(
        dir.path(),
        serde_json::json!({"state":"failed","reason":"store unreadable","at_ms":now}),
    );
    assert_eq!(
        run(dir.path(), INPUT),
        "Opus 4.6 · \x1b[31m✕ Lorengine not answering: store unreadable\x1b[0m\n"
    );
    hook_record(
        dir.path(),
        serde_json::json!({"state":"answering","at_ms":now - 60_000}),
    );
    assert_eq!(
        run(dir.path(), INPUT),
        "Opus 4.6 · \x1b[31m✕ Lorengine cut off\x1b[0m\n"
    );
    // A broken index is the status whatever the last prompt did.
    hook_record(
        dir.path(),
        serde_json::json!({"state":"attached","count":4,"at_ms":now}),
    );
    std::fs::write(dir.path().join("store.sqlite"), "invalid").unwrap();
    assert_eq!(
        run(dir.path(), INPUT),
        "Opus 4.6 · \x1b[31m✕ Lorengine index unreadable\x1b[0m\n"
    );
}
#[test]
fn missing_harness_fields_are_left_out() {
    let dir = TempDir::new().unwrap();
    fixture(dir.path(), true);
    let input = r#"{"model":{"display_name":"Opus 5.5"},"session_name":"","transcript_path":"/nonexistent/session.jsonl","context_window":{"used_percentage":null}}"#;
    assert_eq!(
        run(dir.path(), input),
        "Opus 5.5 · \x1b[33m◇ Lorengine no prompt yet\x1b[0m\n"
    );
}
#[test]
fn down_matches_recovered_red() {
    let dir = TempDir::new().unwrap();
    fixture(dir.path(), false);
    assert_eq!(
        run(dir.path(), INPUT),
        "Opus 4.6 · \x1b[31m◇ Lorengine down\x1b[0m\n"
    );
}
#[test]
fn no_store_still_prints_model_and_creates_nothing() {
    let dir = TempDir::new().unwrap();
    assert_eq!(
        run(dir.path(), INPUT),
        "Opus 4.6 · \x1b[33m◇ Lorengine no index\x1b[0m\n"
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}
#[test]
fn locked_matches_recovered_amber_before_reading_store() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("off.lock"), "off").unwrap();
    std::fs::write(dir.path().join("store.sqlite"), "invalid").unwrap();
    assert_eq!(
        run(dir.path(), INPUT),
        "Opus 4.6 · \x1b[33m◇ Lorengine off\x1b[0m\n"
    );
}
#[test]
fn corrupt_store_is_red_with_model() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("store.sqlite"), "invalid").unwrap();
    assert_eq!(
        run(dir.path(), INPUT),
        "Opus 4.6 · \x1b[31m✕ Lorengine index unreadable\x1b[0m\n"
    );
}
#[test]
fn malformed_input_and_missing_display_name_fail_open() {
    let dir = TempDir::new().unwrap();
    assert_eq!(
        run(dir.path(), "invalid"),
        "Unknown · \x1b[33m◇ Lorengine ?\x1b[0m\n"
    );
    assert!(run(dir.path(), r#"{"model":{"id":"active-model"}}"#).starts_with("active-model · "));
    assert!(run(
        dir.path(),
        r#"{"model":{"display_name":"Opus\n\u001b[31m"}}"#
    )
    .starts_with("Opus[31m · "));
}

#[test]
fn a_harness_notice_leaves_the_last_outcome_standing() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let hooks = dir.path().join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let before =
        r#"{"state":"attached","adapter":"claude","at_ms":1,"took_ms":20,"count":4,"reason":""}"#;
    std::fs::write(hooks.join("notice-session.json"), before).unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_lorengine-instant-hook"))
        .arg("claude")
        .env("LORENGINE_HOOKS_ENABLED", "1")
        .env("LORENGINE_HOOK_STATE", &hooks)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let event = serde_json::json!({"session_id": "notice-session", "hook_event_name": "UserPromptSubmit",
        "prompt": "<task-notification>\n<status>completed</status>\n</task-notification>"});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(event.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
    assert_eq!(
        std::fs::read_to_string(hooks.join("notice-session.json")).unwrap(),
        before
    );
}

#[test]
fn malformed_or_impossible_outcomes_never_claim_no_prompt_or_success() {
    let dir = TempDir::new().unwrap();
    fixture(dir.path(), true);
    std::fs::create_dir_all(dir.path().join("hooks")).unwrap();
    let path = dir.path().join("hooks/fixture-session.json");
    for record in [
        "{",
        "null",
        r#"{"state":"attached","count":4}"#,
        r#"{"state":"attached","count":0,"at_ms":1}"#,
        r#"{"state":"failed","at_ms":1}"#,
        r#"{"state":"attached","count":4,"at_ms":18446744073709551615}"#,
    ] {
        std::fs::write(&path, record).unwrap();
        let line = run(dir.path(), INPUT);
        assert!(line.contains("unreadable record"), "{record}: {line}");
        assert!(!line.contains("\x1b[32m◆"));
    }
    std::fs::write(&path, " ".repeat(65_537)).unwrap();
    assert!(run(dir.path(), INPUT).contains("unreadable record"));
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(run(dir.path(), INPUT).contains("unreadable record"));
}

#[test]
fn a_side_failure_is_preserved_when_the_index_is_also_unreadable() {
    let dir = TempDir::new().unwrap();
    hook_record(
        dir.path(),
        serde_json::json!({"state":"failed","at_ms":1,
        "reason":"working: unreadable; agent: missing"}),
    );
    std::fs::write(dir.path().join("store.sqlite"), "invalid").unwrap();
    assert!(run(dir.path(), INPUT).contains("working: unreadable; agent: missing"));
}

#[test]
fn a_different_harness_outcome_is_not_this_harness_answer() {
    let dir = TempDir::new().unwrap();
    fixture(dir.path(), true);
    hook_record(
        dir.path(),
        serde_json::json!({"state":"attached","adapter":"claude",
        "count":2,"at_ms":1}),
    );
    let mut input: serde_json::Value = serde_json::from_str(INPUT).unwrap();
    input["adapter"] = "codex".into();
    assert!(run(dir.path(), &input.to_string()).contains("unreadable record"));
    input["adapter"] = "claude".into();
    assert!(run(dir.path(), &input.to_string()).contains("2 attached"));
}

#[test]
fn an_unreadable_store_is_shown_after_one_real_prompt_in_both_adapters() {
    for adapter in ["claude", "codex"] {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("unreadable")).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_lorengine-instant-hook"))
            .arg(adapter)
            .env("HOME", dir.path())
            .env("LORENGINE_HOOKS_ENABLED", "1")
            .env("LORENGINE_WORKING_STORE", dir.path().join("unreadable"))
            .env("LORENGINE_AGENT_STORE", dir.path().join("unreadable"))
            .env_remove("LORENGINE_WORKING_SETTINGS")
            .env_remove("LORENGINE_AGENT_SETTINGS")
            .env("LORENGINE_VOICE_FILED", dir.path().join("no-notes"))
            .env("LORENGINE_HOOK_STATE", dir.path().join("hooks"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let event = serde_json::json!({"session_id":"fixture-session",
            "hook_event_name":"UserPromptSubmit", "prompt":"Lorengine checkpoint policy"});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(event.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let record: serde_json::Value = serde_json::from_slice(
            &std::fs::read(dir.path().join("hooks/fixture-session.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(record["state"], "failed", "{record}");
        assert!(record["reason"]
            .as_str()
            .unwrap()
            .contains("store unreadable"));
        let line = run(dir.path(), INPUT);
        assert!(line.contains("not answering:"), "{line}");
        assert!(line.contains(record["reason"].as_str().unwrap()), "{line}");
    }
}

#[test]
fn five_fields_fit_narrow_and_wide_without_truncating_the_outcome() {
    for adapter in ["claude", "codex"] {
        for width in [100, 160] {
            let dir = TempDir::new().unwrap();
            fixture(dir.path(), true);
            hook_record(
                dir.path(),
                serde_json::json!({"state":"attached", "adapter":adapter,
                "count":2, "at_ms":1}),
            );
            let transcript = dir.path().join("session.jsonl");
            std::fs::write(&transcript, r#"{"timestamp":"2026-10-25T12:00:00Z"}"#).unwrap();
            let payload = serde_json::json!({"adapter":adapter,"session_id":"fixture-session",
                "model":{"display_name":if adapter == "claude" {"Opus 5.5"} else {"GPT-6.1-Sol"}},
                "session_name":"記憶の検索 · very long session title that must fit the terminal width".repeat(3),
                "transcript_path":transcript,"context_window":{"used_percentage":38.0}});
            let mut child = Command::new(env!("CARGO_BIN_EXE_lorengine-status"))
                .env("LORENGINE_WORKING_STORE", dir.path().join("store.sqlite"))
                .env("LORENGINE_OFF_LOCK", dir.path().join("off.lock"))
                .env("LORENGINE_HOOK_STATE", dir.path().join("hooks"))
                .env("COLUMNS", width.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(payload.to_string().as_bytes())
                .unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success());
            let line = String::from_utf8(output.stdout).unwrap();
            assert!(line.contains("2 attached"), "{line}");
            assert!(line.contains("started ") && line.contains("38%"), "{line}");
            let mut escape = false;
            let plain: String = line
                .trim_end()
                .chars()
                .filter(|c| {
                    if *c == '\x1b' {
                        escape = true;
                        return false;
                    }
                    if escape {
                        if *c == 'm' {
                            escape = false;
                        }
                        return false;
                    }
                    true
                })
                .collect();
            assert!(
                ratatui::text::Line::from(plain).width() <= width,
                "{width}: {line}"
            );
        }
    }
}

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
            "format_version":1,"generation_id":"fixture","created_at_unix_ms":1,
            "model_identity":"lorengine-hashing-v1","embedding_dimensions":64,
            "file_count":1,"chunk_count":1,"embedding_count":1,"source_digest":"fixture"
        })
        .to_string()],
    )
    .unwrap();
}
#[test]
fn real_hook_attachment_turns_the_mark_green_in_both_adapters() {
    for adapter in ["claude", "codex"] {
        let dir = TempDir::new().unwrap();
        plant(&dir.path().join("store.sqlite"), "WORKING_ENTRY");
        let mut child = Command::new(env!("CARGO_BIN_EXE_lorengine-instant-hook"))
            .arg(adapter)
            .env("HOME", dir.path())
            .env("LORENGINE_HOOKS_ENABLED", "1")
            .env("LORENGINE_WORKING_STORE", dir.path().join("store.sqlite"))
            .env_remove("LORENGINE_WORKING_SETTINGS")
            .env_remove("LORENGINE_AGENT_SETTINGS")
            .env_remove("LORENGINE_AGENT_STORE")
            .env("LORENGINE_VOICE_FILED", dir.path().join("no-notes"))
            .env("LORENGINE_HOOK_STATE", dir.path().join("hooks"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let event = json!({"session_id":"fixture-session","hook_event_name":"UserPromptSubmit",
            "prompt":"remember our nebula orchard work"});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(event.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("WORKING_ENTRY"));
        let record: serde_json::Value = serde_json::from_slice(
            &std::fs::read(dir.path().join("hooks/fixture-session.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(record["state"], "attached", "{record}");
        assert!(run(dir.path(), INPUT).contains("\x1b[32m◆ Lorengine 1 attached"));
    }
}

#[test]
fn not_asked_is_neutral_even_when_an_unused_store_is_broken() {
    let dir = TempDir::new().unwrap();
    hook_record(
        dir.path(),
        json!({"state":"not asked","result":"not asked",
        "adapter":"claude","at_ms":1,"count":0,"reason":"",
        "sides":[{"side":"working","state":"not asked","reason":""}]}),
    );
    for broken in [false, true] {
        if broken {
            std::fs::write(dir.path().join("store.sqlite"), "invalid").unwrap();
        }
        let line = run(dir.path(), INPUT);
        assert_eq!(line, "Opus 4.6 · ◇ Lorengine not asked for this prompt\n");
        assert!(
            !line.contains("unreadable")
                && !line.contains("\x1b[31m")
                && !line.contains("\x1b[32m")
        );
    }
}

#[test]
fn l02_partial_side_failure_leads_with_what_attached() {
    let dir = TempDir::new().unwrap();
    let reason = "working embedding unavailable or vector query failed; 3 source(s) attached from another side";
    hook_record(
        dir.path(),
        json!({"state":"failed","result":"attached","adapter":"codex",
        "at_ms":1,"count":3,"reason":reason,"sides":[
        {"side":"working","state":"failed","reason":"embedding unavailable or vector query failed"},
        {"side":"agent","state":"answered","reason":""}]}),
    );
    let line = run(dir.path(), INPUT);
    assert!(line.contains("✕ Lorengine partial: 3 attached · working side failed: embedding unavailable or vector query failed"), "{line}");
    assert!(!line.contains("not answering"), "{line}");
    assert!(line.contains("\x1b[31m✕") && !line.contains("\x1b[32m"));
}

#[test]
fn failure_can_render_structured_side_reasons_without_a_summary() {
    let dir = TempDir::new().unwrap();
    hook_record(
        dir.path(),
        json!({"state":"failed","at_ms":1,"reason":"","sides":[
        {"side":"working","state":"answered","reason":""},
        {"side":"agent","state":"failed","reason":"store unreadable"}]}),
    );
    assert!(run(dir.path(), INPUT).contains("not answering: agent store unreadable"));
}

#[test]
fn total_failure_stays_not_answering_and_partial_summary_can_fall_back() {
    let dir = TempDir::new().unwrap();
    for (count, expected) in [
        (0, "not answering: working store unreadable"),
        (2, "partial: 2 attached · working store unreadable"),
    ] {
        hook_record(
            dir.path(),
            json!({"state":"failed","at_ms":1,"count":count,
            "reason":"working store unreadable"}),
        );
        let line = run(dir.path(), INPUT);
        assert!(line.contains(expected), "{line}");
        assert!(line.contains("\x1b[31m✕"));
        assert_eq!(line.contains("not answering"), count == 0);
    }
}
