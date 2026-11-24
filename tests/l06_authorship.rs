//! Authorship and period of every passage, on planted sources only. No text here is from a real store.
use lorengine::source_readers::*;
use serde_json::json;
use std::{fs, path::Path};

fn put(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}
fn lines(records: &[serde_json::Value]) -> String {
    records.iter().map(|r| format!("{r}\n")).collect()
}
fn read(roots: &[SourceRoot]) -> (Vec<Chunk>, Census) {
    let mut chunks = Vec::new();
    let census = read_sources(roots, |c| chunks.push(c));
    (chunks, census)
}
fn root(t: &tempfile::TempDir, kind: Kind, sub: &str) -> SourceRoot {
    SourceRoot {
        kind,
        path: t.path().join(sub),
    }
}
fn omitted(census: &Census, reason: &str) -> u64 {
    census
        .roots
        .iter()
        .map(|c| c.omissions.get(reason).copied().unwrap_or(0))
        .sum()
}
fn home_runs(old: bool) -> String {
    let home = std::env::var("HOME").unwrap();
    format!("{home}/{}_memory/runs", if old { "04" } else { "06" })
}

#[test]
fn claude_only_typed_human_turns_are_his() {
    let t = tempfile::tempdir().unwrap();
    let cwd = t.path().display().to_string();
    let user = |extra: serde_json::Value, content: serde_json::Value| {
        let mut r = json!({"type":"user","sessionId":"planted-own","cwd":cwd,
            "timestamp":"2026-10-03T12:00:00Z","message":{"role":"user","content":content}});
        r.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        r
    };
    let human = json!({"origin":{"kind":"human"},"promptSource":"typed","turnOrigin":"human"});
    put(
        t.path(),
        "claude/p/own.jsonl",
        &lines(&[
            user(human.clone(), json!("planted his first words")),
            user(
                json!({"origin":{"kind":"task-notification"},"promptSource":"system"}),
                json!("planted notification"),
            ),
            user(
                json!({"origin":{"kind":"peer"},"promptSource":"system","turnOrigin":"peer"}),
                json!("planted peer relay"),
            ),
            user(json!({"isMeta":true}), json!("planted skill body")),
            user(json!({"isCompactSummary":true}), json!("planted summary")),
            user(
                human.clone(),
                json!("planted his note\n<pasted_content id=\"p1\">planted pasted report</pasted_content id=\"p1\">"),
            ),
            user(json!({}), json!("<task-notification>planted older envelope</task-notification>")),
            user(json!({}), json!("[Request interrupted by user]")),
            json!({"type":"api-request-blob","sessionId":"planted-own","message":{"role":"user","content":"planted his first words"}}),
        ]),
    );
    put(
        t.path(),
        "claude/p/own/subagents/agent-a1.jsonl",
        &lines(&[user(
            json!({"isSidechain":true,"agentId":"a1"}),
            json!("planted parent agent prompt"),
        )]),
    );
    let (chunks, census) = read(&[root(&t, Kind::Claude, "claude")]);
    let texts: Vec<&str> = chunks.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(chunks.len(), 2, "{texts:?}");
    assert!(
        texts[0].contains("planted his first words")
            || texts[1].contains("planted his first words")
    );
    for chunk in &chunks {
        assert_eq!(chunk.author, Author::Operator);
        assert!(!chunk.text.contains("pasted report"));
        assert_eq!(chunk.metadata["event_time"], "2026-10-03T12:00:00Z");
        assert_eq!(chunk.metadata["period"], "2026-10-03");
        assert!(chunk.metadata["period_basis"].starts_with("record_clock"));
    }
    assert_eq!(census.roots[0].his_turns, 2);
    assert_eq!(census.roots[0].by_period.get("2026-10"), Some(&2));
    for reason in [
        "harness_turn",
        "peer_session_turn",
        "subagent_turn",
        "relayed_block",
        "harness_envelope",
    ] {
        assert!(omitted(&census, reason) > 0, "{reason}");
    }
}

#[test]
fn a_worker_launch_stays_out_and_his_typed_turns_are_his() {
    let t = tempfile::tempdir().unwrap();
    let typed = json!({"origin":{"kind":"human"},"promptSource":"typed","turnOrigin":"human"});
    let record = |cwd: &str, text: &str| {
        let mut r = json!({"type":"user","sessionId":"planted-worker","cwd":cwd,
            "message":{"role":"user","content":text}});
        r.as_object_mut()
            .unwrap()
            .extend(typed.as_object().unwrap().clone());
        r
    };
    let here = t.path().display().to_string();
    // A session opened by handing over a campaign file: the hand-over is the launch, a later turn
    // typed at the terminal is his.
    put(
        t.path(),
        "claude/p/handover.jsonl",
        &lines(&[
            record(
                &here,
                &format!("Read {}/campaign/DIRECTIVE.md and begin.", home_runs(false)),
            ),
            record(&here, "planted words typed into the seat"),
        ]),
    );
    put(
        t.path(),
        "claude/p/launched.jsonl",
        &lines(&[record(
            &format!("{}/campaign", home_runs(false)),
            "planted go",
        )]),
    );
    // The runs folder's old name is history: a seat opened there is his.
    put(
        t.path(),
        "claude/p/old-root.jsonl",
        &lines(&[record(
            &format!("{}/campaign", home_runs(true)),
            "planted old-root seat",
        )]),
    );
    // A directive prompt is never his, wherever it appears.
    put(
        t.path(),
        "claude/p/directive.jsonl",
        &lines(&[record(
            &here,
            "You are task T09 of the planted campaign. Read the directive and begin.",
        )]),
    );
    put(
        t.path(),
        "codex/rollout-worker.jsonl",
        &lines(&[
            json!({"type":"session_meta","payload":{"id":"planted-codex-worker","cwd":format!("{}/x", home_runs(false)),"source":"cli","thread_source":"user"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"planted directive"}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"planted relay"}]}}),
        ]),
    );
    // A chief seat opened under the old name: tool envelopes stay out, his plain turns are his,
    // a directive prompt typed into it is not.
    put(
        t.path(),
        "codex/rollout-chief.jsonl",
        &lines(&[
            json!({"type":"session_meta","payload":{"id":"planted-codex-chief","cwd":format!("{}/x", home_runs(true)),"source":"cli","thread_source":"user"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"QREAM mail from planted-worker: done"}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"planted chief seat words"}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"You are task T07 of the planted campaign."}]}}),
        ]),
    );
    let (chunks, census) = read(&[
        root(&t, Kind::Claude, "claude"),
        root(&t, Kind::Codex, "codex"),
    ]);
    let mut his: Vec<&str> = chunks.iter().map(|c| c.text.as_str()).collect();
    his.sort();
    assert_eq!(
        his,
        [
            "planted chief seat words",
            "planted old-root seat",
            "planted words typed into the seat"
        ]
    );
    assert_eq!(omitted(&census, "worker_session_turn"), 4);
    assert_eq!(omitted(&census, "directive_prompt"), 2);
    assert_eq!(omitted(&census, "harness_envelope"), 1);
}

const PEER: &str = "Another Claude session sent a message:\n<cross-session-message from=\"uds:/planted.sock\" from-name=\"planted-chair\" from-mode=\"bypass\">\nplanted peer request\n</cross-session-message>\n\nThis came from another Claude session \u{2014} not typed by your user, but very likely working on their behalf.";

#[test]
fn peer_session_messages_are_never_his() {
    let t = tempfile::tempdir().unwrap();
    let cwd = t.path().display().to_string();
    // Typed-by-a-person fields on purpose: the text alone must keep a peer's message out.
    let user = |content: serde_json::Value| {
        json!({"type":"user","sessionId":"planted-peer","cwd":cwd,"timestamp":"2026-10-25T23:35:00Z",
            "origin":{"kind":"human"},"promptSource":"typed","turnOrigin":"human",
            "message":{"role":"user","content":content}})
    };
    put(
        t.path(),
        "claude/p/peer.jsonl",
        &lines(&[
            user(json!("planted his opening words")),
            user(json!(PEER)),
            user(json!(format!(
                "planted his words before\n{PEER}\nplanted his words after"
            ))),
            user(json!([
                {"type":"text","text":"<system-reminder>\nplanted reminder\n</system-reminder>"},
                {"type":"text","text":PEER}
            ])),
            json!({"type":"user","sessionId":"planted-peer","cwd":cwd,"isMeta":true,
                "origin":{"kind":"peer","from":"uds:/planted.sock"},"promptSource":"system","turnOrigin":"peer",
                "message":{"role":"user","content":PEER}}),
        ]),
    );
    let (chunks, census) = read(&[root(&t, Kind::Claude, "claude")]);
    let texts: Vec<&str> = chunks.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(chunks.len(), 2, "{texts:?}");
    for text in &texts {
        assert!(
            !text.contains("peer request") && !text.contains("Claude session"),
            "{text}"
        );
        assert!(!text.contains("cross-session"), "{text}");
    }
    assert!(
        texts[1].contains("planted his words before")
            && texts[1].contains("planted his words after")
    );
    assert_eq!(census.roots[0].his_turns, 2);
    // Per text part: the harness-marked record and the planted ones alike leave nothing of his.
    assert_eq!(omitted(&census, "relayed_only"), 4);

    // Codex has no peer channel of its own; a relayed peer message or a tool's queue line is not his.
    let here = t.path().display().to_string();
    let msg = |text: &str| json!({"type":"response_item","timestamp":"2026-10-25T23:40:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
    put(
        t.path(),
        "codex/own.jsonl",
        &lines(&[
            json!({"type":"session_meta","payload":{"id":"planted-codex-peer","cwd":here,"source":"cli","thread_source":"user"}}),
            msg("planted codex words of his"),
            msg(PEER),
            msg(&format!("{PEER}\nplanted codex reply of his")),
            msg("QREAM resume planted-wave/T1 after a restart"),
            msg("Orchestrator wake (03:10): a planted task ended"),
        ]),
    );
    let (chunks, census) = read(&[root(&t, Kind::Codex, "codex")]);
    let texts: Vec<&str> = chunks.iter().map(|c| c.text.trim()).collect();
    assert_eq!(
        texts,
        ["planted codex words of his", "planted codex reply of his"]
    );
    assert_eq!(omitted(&census, "relayed_only"), 1);
    assert_eq!(omitted(&census, "harness_envelope"), 2);
}

#[test]
fn codex_agent_threads_and_envelopes_are_not_his() {
    let t = tempfile::tempdir().unwrap();
    let here = t.path().display().to_string();
    let msg = |text: &str| json!({"type":"response_item","timestamp":"2026-10-20T03:30:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
    put(
        t.path(),
        "codex/own.jsonl",
        &lines(&[
            json!({"type":"session_meta","payload":{"id":"planted-codex-own","cwd":here,"source":"cli","thread_source":"user"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[
                {"type":"input_text","text":"# AGENTS.md instructions for /x\nplanted rules"},
                {"type":"input_text","text":"<environment_context>\n  <cwd>/x</cwd>\n</environment_context>"}]}}),
            msg("planted codex words of his"),
            msg("<turn_aborted>\nplanted abort</turn_aborted>"),
        ]),
    );
    put(
        t.path(),
        "codex/guardian.jsonl",
        &lines(&[
            json!({"type":"session_meta","payload":{"id":"planted-guardian","cwd":here,"source":{"subagent":{"other":"guardian"}},"thread_source":"guardian_review","parent_thread_id":"p"}}),
            msg("planted approval request"),
        ]),
    );
    put(
        t.path(),
        "codex/exec.jsonl",
        &lines(&[
            json!({"type":"session_meta","payload":{"id":"planted-exec","cwd":here,"source":"exec","thread_source":"user"}}),
            msg("planted automation prompt"),
        ]),
    );
    let (chunks, census) = read(&[root(&t, Kind::Codex, "codex")]);
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].text, "planted codex words of his");
    assert_eq!(chunks[0].metadata["event_time"], "2026-10-20T03:30:00Z");
    assert_eq!(omitted(&census, "subagent_turn"), 1);
    assert_eq!(omitted(&census, "automation_turn"), 1);
    assert_eq!(omitted(&census, "harness_envelope"), 3);
}

#[test]
fn chatgpt_dictation_hidden_turns_and_clock() {
    let t = tempfile::tempdir().unwrap();
    put(t.path(), "chatgpt/raw/c.json", &json!({"conversation_id":"planted-chatgpt","mapping":{
        "u":{"message":{"id":"u","author":{"role":"user"},"create_time":1_759_500_000.25,
            "metadata":{"dictation":true},"content":{"parts":["planted dictated words"]}}},
        "h":{"message":{"id":"h","author":{"role":"user"},"metadata":{"is_visually_hidden_from_conversation":true},
            "content":{"parts":["planted hidden context"]}}},
        "a":{"message":{"author":{"role":"assistant"},"content":{"parts":["planted ledger written by the assistant"]}}}
    }}).to_string());
    let (chunks, census) = read(&[root(&t, Kind::Chatgpt, "chatgpt")]);
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].metadata["entry"], "dictated");
    assert!(chunks[0].metadata["event_time"].starts_with("2025-10-03T"));
    assert_eq!(omitted(&census, "harness_turn"), 1);
    assert_eq!(omitted(&census, "assistant_turn"), 1);
}

#[test]
fn voice_segments_corrections_and_ledgers_carry_their_period_and_author() {
    use sha2::{Digest, Sha256};
    let t = tempfile::tempdir().unwrap();
    let meeting = "voice/2026-10-03-2026-10-03-20_32";
    put(
        t.path(),
        &format!("{meeting}/transcript.json"),
        &json!({"segments":[
            {"source":"microphone","speaker_id":"You","chunk_id":0,"start_ms":0,"text":"planted spoken one"},
            {"source":"microphone","speaker_id":"You","chunk_id":2,"start_ms":30000,"text":"planted spoken two"}
        ]})
        .to_string(),
    );
    put(
        t.path(),
        &format!("{meeting}/metadata.json"),
        &json!({"started_at":"2026-10-04T00:32:00.5Z"}).to_string(),
    );
    let raw = read(&[root(&t, Kind::Voxtype, "voice")]).0;
    assert_eq!(raw.len(), 2);
    let second = raw.iter().find(|c| c.text.contains("two")).unwrap();
    assert_eq!(second.metadata["event_time"], "2026-10-04T00:32:30Z");
    assert!(second.metadata["period_basis"].starts_with("recording_start"));

    // A correction with an appended editorial ledger: the ledger text is not his.
    let corrected = "[0] planted corrected one\n[1] planted corrected two\n## Actionable ledger\nplanted appended ledger\n";
    let run = "runs/2026-10-03-2026-10-03-20_32";
    // The correction's native transcript sits beside it, as the voice-note runs keep it.
    let original = t.path().join(format!("{run}/transcript.json"));
    fs::create_dir_all(original.parent().unwrap()).unwrap();
    fs::copy(
        t.path().join(format!("{meeting}/transcript.json")),
        &original,
    )
    .unwrap();
    put(
        t.path(),
        &format!("{run}/corrected_transcript.md"),
        corrected,
    );
    put(
        t.path(),
        &format!("{run}/corrections.json"),
        &json!({"source":{"kind":"voxtype","path":original,
        "ref":"voxtype:planted","units":2,"metadata":{"started_at":"2026-10-04T00:32:00Z"}},
        "outputs":{"corrected_transcript.md":format!("{:x}",Sha256::digest(corrected))}})
        .to_string(),
    );
    put(
        t.path(),
        &format!("{run}/ledger.json"),
        &json!([{"id":"VN-1","capture":"planted capture","sources":["L1"]}]).to_string(),
    );
    put(
        t.path(),
        "runs/2026-09-21-2026-09-21-16_40/ledger.json",
        &json!([{"id":"VN-2","capture":"planted older capture","sources":["L2"]}]).to_string(),
    );
    let (chunks, census) = read(&[
        root(&t, Kind::CorrectedVoice, "runs"),
        root(&t, Kind::VoiceLedger, "runs"),
    ]);
    assert!(chunks.iter().all(|c| !c.text.contains("appended ledger")));
    assert!(omitted(&census, "editor_text") > 0);
    let corrected: Vec<_> = chunks
        .iter()
        .filter(|c| c.kind == Kind::CorrectedVoice)
        .collect();
    assert_eq!(corrected.len(), 2);
    assert!(corrected
        .iter()
        .all(|c| c.author == Author::Operator && c.metadata["layer"] == "spoken"));
    assert!(corrected
        .iter()
        .any(|c| c.metadata["event_time"] == "2026-10-04T00:32:30Z"));
    let ledgers: Vec<_> = chunks
        .iter()
        .filter(|c| c.kind == Kind::VoiceLedger)
        .collect();
    assert_eq!(ledgers.len(), 2);
    for ledger in &ledgers {
        assert_eq!(ledger.author, Author::Editor);
        assert_eq!(ledger.metadata["author"], "editor");
        assert_eq!(ledger.metadata["layer"], "ledger");
    }
    let older = ledgers.iter().find(|c| c.text.contains("older")).unwrap();
    assert_eq!(older.metadata["period"], "2026-09-21");
    assert_eq!(older.metadata["period_basis"], "folder_name");
    // Editor captures never count as his turns.
    let ledger_root = census
        .roots
        .iter()
        .find(|c| c.kind == "VoiceLedger")
        .unwrap();
    assert_eq!(ledger_root.his_turns, 0);
    assert_eq!(ledger_root.by_author.get(&Author::Editor), Some(&2));
}

#[test]
fn a_passage_without_any_clock_says_so() {
    let t = tempfile::tempdir().unwrap();
    put(
        t.path(),
        "claude/p/s.jsonl",
        &lines(&[
            json!({"type":"user","sessionId":"planted","message":{"role":"user","content":"planted words"}}),
        ]),
    );
    let (chunks, census) = read(&[root(&t, Kind::Claude, "claude")]);
    assert_eq!(chunks[0].metadata["period"], "unknown");
    assert_eq!(chunks[0].metadata["period_basis"], "none");
    assert!(!chunks[0].metadata.contains_key("event_time"));
    assert_eq!(census.roots[0].by_period.get("unknown"), Some(&1));
}

#[test]
fn a_text_correction_of_his_meeting_is_his_and_supersedes_the_raw_meeting() {
    use sha2::{Digest, Sha256};
    let t = tempfile::tempdir().unwrap();
    let meetings = "voice/meetings";
    let segment = |speaker: &str| json!({"source":"microphone","speaker_id":speaker,"chunk_id":0,"start_ms":0,"text":"planted raw words"});
    // An edited document beside his meeting's native transcript, numbered line by line,
    // with an editorial section at its end.
    let edited = "planted edited document\n";
    let corrected = "[1] planted line one\n[2] planted line two\n## Actionable ledger\nplanted editorial line\n";
    let plant = |id: &str, speakers: &[&str], declared: &str| {
        let meeting = format!("{meetings}/{id}");
        put(
            t.path(),
            &format!("{meeting}/transcript.json"),
            &json!({"segments": speakers.iter().map(|s| segment(s)).collect::<Vec<_>>()})
                .to_string(),
        );
        put(
            t.path(),
            &format!("{meeting}/normalized_transcript.md"),
            edited,
        );
        put(
            t.path(),
            &format!("runs/{id}/corrected_transcript.md"),
            corrected,
        );
        put(
            t.path(),
            &format!("runs/{id}/corrections.json"),
            &json!({"source":{"kind":"text","path":t.path().join(format!("{meeting}/normalized_transcript.md")),
            "ref":"planted","units":2,"first_index":1,"sha256":declared,
            "metadata":{"started_at":"2026-10-03T20:32:00Z"}},
            "outputs":{"corrected_transcript.md":format!("{:x}",Sha256::digest(corrected))}})
            .to_string(),
        );
    };
    let hash = format!("{:x}", Sha256::digest(edited));
    plant("his", &["You"], &hash);
    plant("mixed", &["You", "Speaker 2"], &hash);
    plant("changed", &["You"], &"0".repeat(64));
    let (chunks, census) = read(&[
        root(&t, Kind::CorrectedVoice, "runs"),
        root(&t, Kind::Voxtype, meetings),
    ]);
    let in_run = |id: &str| {
        chunks
            .iter()
            .filter(|c| {
                c.kind == Kind::CorrectedVoice && c.locator.contains(&format!("/runs/{id}/"))
            })
            .count()
    };
    // His meeting: both numbered lines are his; the editorial section is not.
    assert_eq!(in_run("his"), 2);
    assert!(chunks.iter().all(|c| !c.text.contains("editorial")));
    // A meeting with another voice, or a provenance changed since the receipt: unattributed.
    assert_eq!(in_run("mixed"), 0);
    assert_eq!(in_run("changed"), 0);
    assert!(omitted(&census, "meeting_not_his_alone") > 0);
    assert!(omitted(&census, "correction_provenance_changed") > 0);
    // His meeting's raw recording gives way to the correction; the others keep theirs.
    let raw = chunks.iter().filter(|c| c.kind == Kind::Voxtype).count();
    assert_eq!(raw, 2);
    assert_eq!(omitted(&census, "superseded_by_corrected"), 1);
}

#[test]
fn a_rejected_correction_is_named_by_what_stopped_it_not_by_its_preamble() {
    use sha2::{Digest, Sha256};
    let t = tempfile::tempdir().unwrap();
    // A preamble line before the units, and one unit fewer than the receipt declares.
    let corrected = "planted preamble\n[0] planted only unit\n";
    put(
        t.path(),
        "runs/n/transcript.json",
        &json!({"segments":[]}).to_string(),
    );
    put(t.path(), "runs/n/corrected_transcript.md", corrected);
    put(
        t.path(),
        "runs/n/corrections.json",
        &json!({"source":{"kind":"voxtype","path":t.path().join("runs/n/transcript.json"),
        "ref":"planted","units":2},
        "outputs":{"corrected_transcript.md":format!("{:x}",Sha256::digest(corrected))}})
        .to_string(),
    );
    let (_, census) = read(&[root(&t, Kind::CorrectedVoice, "runs")]);
    let codes: Vec<_> = census
        .roots
        .iter()
        .flat_map(|r| r.rejected_corrections.values().cloned())
        .collect();
    assert_eq!(codes, ["correction_unit_count_mismatch"]);
}
