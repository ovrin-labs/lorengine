//! Who wrote a turn recorded in his seat. A native "user" record is his only on harness evidence:
//! a session he opened himself, a turn the harness marks as typed by a person, and text that is not
//! an envelope the harness, a tool or another agent placed there. Everything else is relayed text,
//! counted by reason and never indexed as his words. This decides authorship of passages only;
//! who may read them is the caller core's decision.
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Campaign boundaries for authorship. A session launched under one, or opened by handing over a
/// file under one, is a worker's session: its launch turn was written by an agent.
/// Today's means: the institutional runs folder and the skill-proof proving ground where agents
/// start proof cases. The runs folder's name before the namespace move is history, not a worker
/// marker: his own seats were opened there too (orchestrator's ruling, 28 Oct).
pub fn campaign_roots() -> Vec<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| {
            ["06_memory/runs", "Work/canonproof"]
                .into_iter()
                .map(|root| home.join(root))
                .collect()
        })
        .unwrap_or_default()
}

/// The session opened as a worker: launched under a campaign root, or its first prompt hands over a file under one.
pub fn opened_as_worker(launch: Option<&str>, first_prompt: &str, roots: &[PathBuf]) -> bool {
    let under = |path: &Path| path.is_absolute() && roots.iter().any(|root| path.starts_with(root));
    launch.is_some_and(|l| under(Path::new(l)))
        || first_prompt.split_whitespace().any(|word| {
            let word = word
                .trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '(' | ')' | ',' | ';' | ':'))
                .trim_end_matches('.');
            word.starts_with('/') && under(Path::new(word))
        })
}

/// Which part of the worker test fired, for counts: `launch` or `first`, and the root's place in
/// `campaign_roots` (0: the runs folder, 1: its predecessor, 2: the proving ground).
pub fn worker_reason(
    launch: Option<&str>,
    first_prompt: &str,
    roots: &[PathBuf],
) -> Option<String> {
    let root_of = |path: &Path| {
        path.is_absolute()
            .then(|| roots.iter().position(|root| path.starts_with(root)))
            .flatten()
    };
    if let Some(at) = launch.and_then(|l| root_of(Path::new(l))) {
        return Some(format!("launch:{at}"));
    }
    first_prompt.split_whitespace().find_map(|word| {
        let word = word
            .trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '(' | ')' | ',' | ';' | ':'))
            .trim_end_matches('.');
        word.starts_with('/')
            .then(|| root_of(Path::new(word)))
            .flatten()
            .map(|at| format!("first:{at}"))
    })
}

/// A Claude Code record the harness marks as typed at the terminal by a person.
pub fn typed_by_person(record: &Value) -> bool {
    record.get("promptSource").and_then(Value::as_str) == Some("typed")
        && record.get("turnOrigin").and_then(Value::as_str) == Some("human")
}

/// A turn that launches a task: an agent's directive prompt, never his words wherever it appears.
pub fn directive_prompt(text: &str) -> bool {
    let lower = text.trim_start().to_lowercase();
    lower.starts_with("you are task ")
        || lower.contains("your directive is the file")
        || (lower.contains("your directive is ")
            && lower.contains("carry it out exactly as written"))
}

/// A Claude Code record that is not a person's typed turn, from the harness's own fields.
pub fn claude_relay(record: &Value) -> Option<&'static str> {
    let flag = |key: &str| record.get(key).and_then(Value::as_bool) == Some(true);
    if flag("isSidechain")
        || record
            .get("agentId")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    {
        return Some("subagent_turn");
    }
    match record.pointer("/origin/kind").and_then(Value::as_str) {
        Some("human") | None => (),
        Some("peer") => return Some("peer_session_turn"),
        Some(_) => return Some("harness_turn"),
    }
    if flag("isMeta") || flag("isCompactSummary") || flag("isVisibleInTranscriptOnly") {
        return Some("harness_turn");
    }
    if record
        .get("promptSource")
        .and_then(Value::as_str)
        .is_some_and(|s| !matches!(s, "typed" | "queued"))
        || record
            .get("turnOrigin")
            .and_then(Value::as_str)
            .is_some_and(|s| s != "human")
        || record.get("entrypoint").and_then(Value::as_str) == Some("sdk-cli")
    {
        return Some("harness_turn");
    }
    None
}

/// A Codex thread started by an agent or an automation rather than by him at a client.
pub fn codex_thread_relay(meta: &Value) -> Option<&'static str> {
    if meta.get("parent_thread_id").is_some_and(|v| !v.is_null())
        || meta.get("source").is_some_and(Value::is_object)
        || meta
            .get("thread_source")
            .and_then(Value::as_str)
            .is_some_and(|s| s != "user")
    {
        return Some("subagent_turn");
    }
    match meta.get("source").and_then(Value::as_str) {
        Some("cli" | "vscode") | None => None,
        Some(_) => Some("automation_turn"),
    }
}

/// Plain-text lines the harnesses write into a user record (today's list).
const HARNESS_LINES: &[&str] = &[
    "[Request interrupted by user",
    "Caveat: The messages below were generated",
    "This session is being continued from a previous conversation",
    "[Cross-session idle notice]",
    "Base directory for this skill",
    "# AGENTS.md instructions",
    "# Files pasted by the user",
    // QREAM's own messages, typed into a seat by the tool.
    "QREAM mail from ",
    "QREAM follow-up ",
    "QREAM run ",
    "QREAM resume ",
    "Orchestrator wake (",
];

/// Blocks inside his turn that hold someone else's text (today's list): harness reminders, pastes
/// and another session's message.
const RELAYED_BLOCKS: &[(&str, &str)] = &[
    ("<system-reminder", "</system-reminder"),
    ("<pasted_content", "</pasted_content"),
    ("<cross-session-message", "</cross-session-message"),
];

/// Whole lines the harness writes around a relayed block inside his turn (today's list).
const RELAYED_LINES: &[&str] = &[
    "Another Claude session sent",
    "This came from another Claude session",
    "[Image: source:",
    "[Image: original ",
];

fn strip_block(text: &mut String, open: &str, close: &str) -> bool {
    let mut stripped = false;
    while let Some(start) = text.find(open) {
        let end = text[start..]
            .find(close)
            .and_then(|at| {
                let from = start + at;
                text[from..].find('>').map(|gt| from + gt + 1)
            })
            .unwrap_or(text.len());
        text.replace_range(start..end, "");
        stripped = true;
    }
    stripped
}

/// An envelope opens with a lowercase markup tag, e.g. `<environment_context>` or `<task-notification>`.
fn envelope(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('<') else {
        return false;
    };
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
        .collect();
    !name.is_empty()
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && rest[name.len()..].starts_with(['>', ' ', '\n', '/'])
}

/// Which envelope rule a text part meets, for counts: the tag name of a tag-shaped opening, or the
/// harness line it starts with. Names and fixed prefixes only, never the text.
pub fn envelope_kind(text: &str) -> Option<String> {
    let trimmed = text.trim_start();
    if envelope(trimmed) {
        let name: String = trimmed
            .trim_start_matches(['<', '/'])
            .chars()
            .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
            .collect();
        return Some(format!("<{name}"));
    }
    HARNESS_LINES
        .iter()
        .find(|p| trimmed.starts_with(*p))
        .map(|p| (*p).to_owned())
}

/// His own words in one text part of a person's turn, with relayed blocks removed.
/// `Err` names why nothing of his remains; `Ok((text, true))` means relayed text was removed.
pub fn his_text(text: &str) -> Result<(String, bool), &'static str> {
    let trimmed = text.trim_start();
    if envelope(trimmed)
        && !RELAYED_BLOCKS
            .iter()
            .any(|(open, _)| trimmed.starts_with(open))
    {
        return Err("harness_envelope");
    }
    if HARNESS_LINES.iter().any(|p| trimmed.starts_with(p)) {
        return Err("harness_envelope");
    }
    let mut own = text.to_owned();
    let mut stripped = false;
    for (open, close) in RELAYED_BLOCKS {
        stripped |= strip_block(&mut own, open, close);
    }
    // The harness's own lines around relayed text (image annotations, a peer message's opening
    // and closing notice), not his typed words.
    let relayed_line = |line: &str| {
        let line = line.trim_start();
        RELAYED_LINES.iter().any(|p| line.starts_with(p))
    };
    if own.split_inclusive('\n').any(relayed_line) {
        own = own
            .split_inclusive('\n')
            .filter(|line| !relayed_line(line))
            .collect();
        stripped = true;
    }
    if stripped && own.trim().is_empty() {
        return Err("relayed_only");
    }
    let rest = own.trim_start();
    if stripped && (envelope(rest) || HARNESS_LINES.iter().any(|p| rest.starts_with(p))) {
        return Err("harness_envelope");
    }
    Ok((own, stripped))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_harness_fields_decide() {
        let human = json!({"origin":{"kind":"human"},"promptSource":"typed","turnOrigin":"human"});
        assert_eq!(claude_relay(&human), None);
        assert_eq!(claude_relay(&json!({})), None);
        for (record, reason) in [
            (json!({"isSidechain":true}), "subagent_turn"),
            (json!({"agentId":"a1"}), "subagent_turn"),
            (json!({"isMeta":true}), "harness_turn"),
            (json!({"isCompactSummary":true}), "harness_turn"),
            (
                json!({"origin":{"kind":"task-notification"}}),
                "harness_turn",
            ),
            (
                json!({"origin":{"kind":"peer","from":"uds:x"}}),
                "peer_session_turn",
            ),
            (json!({"promptSource":"sdk"}), "harness_turn"),
            (json!({"turnOrigin":"scheduled"}), "harness_turn"),
            (json!({"entrypoint":"sdk-cli"}), "harness_turn"),
        ] {
            assert_eq!(claude_relay(&record), Some(reason), "{record}");
        }
    }

    #[test]
    fn codex_threads_started_by_agents_are_relayed() {
        assert_eq!(
            codex_thread_relay(&json!({"source":"cli","thread_source":"user"})),
            None
        );
        assert_eq!(codex_thread_relay(&json!({"source":"vscode"})), None);
        assert_eq!(
            codex_thread_relay(&json!({"source":{"subagent":{"other":"guardian"}}})),
            Some("subagent_turn")
        );
        assert_eq!(
            codex_thread_relay(&json!({"source":"cli","parent_thread_id":"p"})),
            Some("subagent_turn")
        );
        assert_eq!(
            codex_thread_relay(&json!({"source":"cli","thread_source":"guardian_review"})),
            Some("subagent_turn")
        );
        assert_eq!(
            codex_thread_relay(&json!({"source":"exec"})),
            Some("automation_turn")
        );
    }

    #[test]
    fn worker_openings_by_launch_or_hand_over() {
        let roots = vec![
            PathBuf::from("/h/06_memory/runs"),
            PathBuf::from("/h/04_memory/runs"),
        ];
        assert!(opened_as_worker(Some("/h/04_memory/runs/x"), "go", &roots));
        assert!(opened_as_worker(
            Some("/h"),
            "Read `/h/06_memory/runs/c/D.md`.",
            &roots
        ));
        assert!(!opened_as_worker(
            Some("/h"),
            "look at /h/06_memory/other",
            &roots
        ));
        assert!(!opened_as_worker(None, "fix the bar", &roots));
        assert!(!opened_as_worker(
            Some("relative/06_memory/runs"),
            "x",
            &[PathBuf::from("relative")]
        ));
    }

    #[test]
    fn relayed_blocks_leave_only_his_words() {
        assert_eq!(his_text("fix it").unwrap(), ("fix it".into(), false));
        assert_eq!(
            his_text("<task-notification>\n<task-id>1</task-id>"),
            Err("harness_envelope")
        );
        assert_eq!(
            his_text("<environment_context>\n</environment_context>"),
            Err("harness_envelope")
        );
        assert_eq!(
            his_text("[Request interrupted by user]"),
            Err("harness_envelope")
        );
        assert_eq!(
            his_text(
                "QREAM mail from gui/dispatcher: T1. Read /x. Acknowledge with: qream ack T1."
            ),
            Err("harness_envelope")
        );
        let (own, stripped) =
            his_text("see this\n<pasted_content id=\"a1\">AGENT REPORT</pasted_content id=\"a1\">\nthoughts?")
                .unwrap();
        assert!(stripped && !own.contains("AGENT REPORT"));
        assert!(own.contains("see this") && own.contains("thoughts?"));
        assert_eq!(
            his_text("<pasted_content>only paste</pasted_content>"),
            Err("relayed_only")
        );
        assert_eq!(
            his_text("<pasted_content>unterminated"),
            Err("relayed_only")
        );
        let (own, _) = his_text("[Image: source: /tmp/x.png]\nlook [Image #1]").unwrap();
        assert_eq!(own, "look [Image #1]");
        assert_eq!(
            his_text("hi <system-reminder>harness</system-reminder> there")
                .unwrap()
                .0,
            "hi  there"
        );
        let peer = "Another Claude session sent a message:\n<cross-session-message from=\"uds:/s\" from-name=\"chair\">\nplanted peer request\n</cross-session-message>\n\nThis came from another Claude session \u{2014} not typed by your user.";
        assert_eq!(his_text(peer), Err("relayed_only"));
        let (own, stripped) = his_text(&format!("my words first\n{peer}\nand mine after")).unwrap();
        assert!(stripped && !own.contains("planted peer") && !own.contains("Claude session"));
        assert!(own.contains("my words first") && own.contains("and mine after"));
        assert_eq!(
            his_text(&format!("<system-reminder>r</system-reminder>\n{peer}")),
            Err("relayed_only")
        );
        assert_eq!(
            his_text("<system-reminder>r</system-reminder>\nQREAM run w1, task T1"),
            Err("harness_envelope")
        );
        assert_eq!(
            his_text("Orchestrator wake (03:10): a task ended"),
            Err("harness_envelope")
        );
        // Comparisons and arrows he types are not envelopes.
        assert!(his_text("<3 thanks").is_ok());
        assert!(his_text("< 5 items please").is_ok());
        assert!(his_text("<Button> is wrong").is_ok());
    }
}
