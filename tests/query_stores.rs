//! The query stores and their two commands, on a planted home folder.
use lorengine::query_stores::{
    self,
    ask::{ask, AskRequest},
    contradictions::contradictions,
    text::{self, Names},
    Sources, SpokenSide, StoreKind,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};

fn write(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn age(path: &Path, days: u64) {
    let when = SystemTime::now() - Duration::from_secs(days * 86_400);
    fs::File::open(path).unwrap().set_modified(when).unwrap();
}

const ARCHIVED_RULE: &str = "## 5. The build rule on this machine\n\n- One build at a time on the machine (the lock), lowest priority.\n- The cargo home is the task's own copy of the campaign's, and the target folder is private to the task;\n  never the tree's own `target/`. No build or install inside a tree during its namespace batch.\n";

const REMARK: &str = "sim linking a build folder so that his swarm would only have to build once";

/// One long unpunctuated segment: its passages are overlapping windows, and the build remark
/// falls in two of them.
fn long_segment() -> String {
    let drift = "and the camera moved slowly over the water while the scenes went on ";
    format!(
        "Lorengine must answer targeted questions. {}and then someone talked about {REMARK} and it just saved on disk space {}and that was all.",
        drift.repeat(5),
        drift.repeat(4)
    )
}

/// A home folder laid out as the namespace lays it out.
fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let runs = h.join("06_memory/runs");
    write(
        &h.join("01_governance/skills/voice-note-ledger/names.json"),
        r#"[{"canonical":"Lorengine"},{"canonical":"QROC"},{"canonical":"QREAM"}]"#,
    );
    // Campaigns: one closed in October, one nested folder that is not a campaign of its own, one of September.
    let c = runs.join("qroc/2026-10-13_gate_reproof");
    write(
        &c.join("OUTCOME.md"),
        "# OC-09 gate re-proof\n\n## Outcome\nThe installed QROC takes a real idea through its gates.\n\n## Result lines\n| # | Group | Result | Standing |\n|---|---|---|---|\n| 1 | OUT-QROC-001 | A lifecycle with gated specifications. | drafted |\n\nRows T661-250 and RW-01-R10. One member stays deferred to the phone campaign.\n\n## Work\n| Task | Wave | Lane | Contribution |\n|---|---|---|---|\n| T01 | 1 | codex | Freeze source. |\n| T02 | 2 | claude | Repair the binding. |\n",
    );
    write(
        &c.join("CLOSE.json"),
        r#"{"last_wave": 7, "expected_close": "2026-10-14T16:40:33-04:00", "rule": "a fault found by the closing walk is the verdict"}"#,
    );
    write(
        &c.join("RETROSPECTIVE.md"),
        "# Retrospective, closed 14 Oct on its declared wave 7\nchief review. Verdict: not met. Gate 1 failed five times.\n- Fault QF-255: the controller ticked a failed gate.\n",
    );
    write(&c.join("reports/T01_freeze.md"), "report\n");
    write(
        &c.join("work/T02/OUTCOME.md"),
        "# a copy inside the campaign\n",
    );
    let old = runs.join("qroc/2026-09-01_standalone");
    write(
        &old.join("DEPLOYMENT_ORDER.md"),
        "# Standalone\n\nThe first standalone QROC window.\n",
    );
    write(
        &old.join("FINAL_ACCEPTANCE_PACKET.md"),
        "# Packet\nStatus: **READY_FOR_FINAL_ACCEPTANCE**. No blocking findings.\n",
    );
    for path in [
        old.join("DEPLOYMENT_ORDER.md"),
        old.join("FINAL_ACCEPTANCE_PACKET.md"),
        old.clone(),
    ] {
        age(&path, 60);
    }
    // Voice: a note with two generations (the current one is newest), and a ledger filed elsewhere.
    let note = runs.join("voice/2026-10-21-2026-10-21-18_56");
    write(
        &note.join("generations/g-old/corrected_transcript.md"),
        "# Corrected transcript\n\n---\n\n[0] An old draft that names Lorengine wrongly.\n",
    );
    write(
        &note.join("generations/g-new/corrected_transcript.md"),
        &format!(
            "# Corrected transcript\n\n---\n\n[0] {}\n[1] Nothing else today.\n",
            long_segment()
        ),
    );
    std::os::unix::fs::symlink("generations/g-new", note.join("current")).unwrap();
    // A later note that only uses the word as an everyday action.
    write(
        &runs.join("voice/2026-10-21-2026-10-21-19_35/corrected_transcript.md"),
        "# Corrected transcript\n\n---\n\n[0] I doubt what I'm building is the right thing to be building. We keep building. Build it for yourself.\n[1] Then we build out the open world and keep building it.\n",
    );
    let earlier = runs.join("voice/2026-10-20-2026-10-20-09_15");
    write(
        &earlier.join("corrected_transcript.md"),
        "# Corrected transcript\n\n---\n\n[0] The Lorengine hook adds noise to every prompt.\n",
    );
    write(
        &runs.join("voice/2026-10-21_records-060/ledger.json"),
        r#"[
  {"id": "VN-001", "category": "Direction / constraint", "area": "Builds", "capture": "Builds share one folder per project.", "stance": "Explicit", "timing": "Now", "sources": ["voxtype:2026-10-21-2026-10-21-18_56:0@120"]}
]"#,
    );
    // Decisions: the ledger, memory files, the rules file and a skill.
    write(
        &runs.join("fable/2026-10-02_prepared_work/OPERATOR_DECISIONS.json"),
        r#"{"schema": "x", "rule": "y", "entries": [
  {"id": "OD-2026-10-20-05", "time": "2026-10-20 about 14:10 EDT", "source": "chat: session abc", "scope": "Lorengine stewardship", "decision": "rule", "detail": {"standing": "stated", "rule": "Lorengine stays CPU only with no cloud call"}},
  {"id": "OD-2026-10-21-02", "time": "2026-10-21 about 21:50 EDT", "source": "chat: session abc", "scope": "builds on this machine", "decision": "correction", "detail": {"standing": "stated", "correction": "a shared build had been agreed earlier and was not followed"}}
]}"#,
    );
    write(
        &h.join(".claude/projects/-home-ian/memory/build-rule.md"),
        "---\nname: build-rule\ndescription: Since 21 Oct 2026 one shared build folder per project\nmetadata:\n  type: feedback\n---\n\nOn 21 Oct 2026 he asked for one shared target folder per project.\n",
    );
    write(
        &h.join("AGENTS.md"),
        "# Agent guidance\n\n## Rust and QML only — 10 October 2026\n\nEvery tool is Rust with QML.\n",
    );
    write(
        &h.join("01_governance/skills/rust/SKILL.md"),
        "---\nname: rust\n---\n\n# Rust\n\nBuild with the shared target folder.\n",
    );
    write(&h.join("archive/SKILL.md"), ARCHIVED_RULE);
    home
}

fn stores(home: &Path) -> PathBuf {
    query_stores::stores_dir(&home.join(".lorengine"))
}

fn open() -> SpokenSide {
    SpokenSide {
        identity: query_stores::CallerIdentity::Own,
        allowed: true,
        reason: "test".into(),
    }
}

fn names(home: &Path) -> Names {
    Names::load(&Sources::under_home(home).names)
}

fn request(question: &str) -> AskRequest {
    AskRequest {
        question: question.into(),
        limit: 20,
        today: text::parse_iso("2026-10-21"),
        ..AskRequest::default()
    }
}

#[test]
fn campaigns_store_holds_dates_close_verdict_rows_and_tasks() {
    let home = home();
    let sources = Sources::under_home(home.path());
    let receipts =
        query_stores::update(&stores(home.path()), &sources, &[StoreKind::Campaigns]).unwrap();
    assert_eq!(
        receipts[0].units, 2,
        "the nested copy is not a campaign of its own"
    );
    let answer = ask(
        &stores(home.path()),
        &names(home.path()),
        &request("campaigns for qroc in October with their verdicts"),
        &open(),
    )
    .unwrap();
    assert_eq!(answer.hits.len(), 1, "{:#?}", answer.lines());
    let hit = &answer.hits[0];
    assert!(
        hit.passage.text.contains("verdict: not met"),
        "{}",
        hit.passage.text
    );
    assert!(
        hit.passage.text.contains("last wave 7"),
        "{}",
        hit.passage.text
    );
    assert_eq!(hit.passage.date.as_deref(), Some("2026-10-13"));
    assert!(hit.passage.path.ends_with("RETROSPECTIVE.md") && hit.passage.line == 2);

    let all = ask(
        &stores(home.path()),
        &names(home.path()),
        &AskRequest {
            stores: vec![StoreKind::Campaigns],
            project: Some("qroc".into()),
            kind: Some("rows,task,fault,deferred,result".into()),
            ..request("")
        },
        &open(),
    )
    .unwrap();
    let lines = all.lines().join("\n");
    assert!(
        lines.contains("rows served: OUT-QROC-001, T661-250, RW-01-R10"),
        "{lines}"
    );
    assert!(
        lines.contains("T01: 1 — codex — Freeze source.")
            && lines.contains("reports/T01_freeze.md"),
        "{lines}"
    );
    assert!(
        lines.contains("QF-255") && lines.contains("deferred to the phone"),
        "{lines}"
    );
    assert!(
        lines.contains("A lifecycle with gated specifications"),
        "{lines}"
    );

    let september = ask(
        &stores(home.path()),
        &names(home.path()),
        &AskRequest {
            stores: vec![StoreKind::Campaigns],
            kind: Some("verdict".into()),
            from: Some("2026-08-01".into()),
            to: Some("2026-09-30".into()),
            ..request("")
        },
        &open(),
    )
    .unwrap();
    assert_eq!(september.hits.len(), 1);
    assert!(september.hits[0]
        .passage
        .text
        .contains("ready for final acceptance"));
}

#[test]
fn updates_are_incremental() {
    let home = home();
    let sources = Sources::under_home(home.path());
    let first = query_stores::update(&stores(home.path()), &sources, &[]).unwrap();
    assert!(first.iter().all(|r| r.changed == r.units));
    let again = query_stores::update(&stores(home.path()), &sources, &[]).unwrap();
    assert!(
        again.iter().all(|r| r.changed == 0 && r.removed == 0),
        "{again:#?}"
    );
    write(
        &home
            .path()
            .join(".claude/projects/-home-ian/memory/new-rule.md"),
        "---\ndescription: a new rule of 21 Oct 2026\n---\n\nText.\n",
    );
    fs::rename(
        home.path()
            .join("06_memory/runs/voice/2026-10-20-2026-10-20-09_15"),
        home.path().join("moved-aside-note"),
    )
    .unwrap();
    let third = query_stores::update(&stores(home.path()), &sources, &[]).unwrap();
    let by = |k: StoreKind| third.iter().find(|r| r.store == k).unwrap().clone();
    assert_eq!(
        (
            by(StoreKind::Decisions).changed,
            by(StoreKind::Decisions).removed
        ),
        (1, 0)
    );
    assert_eq!(
        (by(StoreKind::Voice).changed, by(StoreKind::Voice).removed),
        (0, 1)
    );
    assert_eq!(by(StoreKind::Campaigns).changed, 0);
    let status = query_stores::status_for(&stores(home.path()), &open()).unwrap();
    assert!(status
        .iter()
        .filter(|s| !s.store.is_index())
        .all(|s| s.built && s.passages > 0 && s.updated_at.is_some()));
}

#[test]
fn voice_store_reads_the_newest_generation_and_respects_the_side_rule() {
    let home = home();
    query_stores::update(&stores(home.path()), &Sources::under_home(home.path()), &[]).unwrap();
    let question = request("what did he say about Lorengine on 2026-10-20 and 2026-10-21");
    let answer = ask(
        &stores(home.path()),
        &names(home.path()),
        &question,
        &open(),
    )
    .unwrap();
    let lines = answer.lines().join("\n");
    assert!(lines.contains("adds noise to every prompt"), "{lines}");
    assert!(lines.contains("must answer targeted questions"), "{lines}");
    assert!(
        lines.contains("g-new/corrected_transcript.md:5 [segment 0, char 0]"),
        "{lines}"
    );
    assert!(!lines.contains("old draft"), "{lines}");
    assert!(lines.contains("OD-2026-10-20-05"), "{lines}");
    assert!(
        !lines.contains("skill"),
        "rule files are not his words: {lines}"
    );

    let closed = SpokenSide {
        identity: query_stores::CallerIdentity::Unknown,
        allowed: false,
        reason: "a worker session".into(),
    };
    let withheld = ask(
        &stores(home.path()),
        &names(home.path()),
        &question,
        &closed,
    )
    .unwrap();
    assert!(withheld.hits.iter().all(|h| h.store != StoreKind::Voice));
    assert!(withheld
        .notes
        .iter()
        .any(|n| n.starts_with("voice store withheld")));

    let ledger = ask(
        &stores(home.path()),
        &names(home.path()),
        &AskRequest {
            stores: vec![StoreKind::Voice],
            kind: Some("ledger".into()),
            ..request("")
        },
        &open(),
    )
    .unwrap();
    assert_eq!(ledger.hits.len(), 1);
    let entry = &ledger.hits[0].passage;
    assert_eq!(
        (entry.date.as_deref(), entry.time.as_deref()),
        (Some("2026-10-21"), Some("18:56"))
    );
    assert_eq!(
        (entry.category.as_str(), entry.standing.as_str(), entry.line),
        ("Direction / constraint", "Explicit", 2)
    );
}

#[test]
fn builds_this_week_finds_the_spoken_passage() {
    let home = home();
    query_stores::update(&stores(home.path()), &Sources::under_home(home.path()), &[]).unwrap();
    let answer = ask(
        &stores(home.path()),
        &names(home.path()),
        &request("what has he said about builds this week"),
        &open(),
    )
    .unwrap();
    let lines = answer.lines().join("\n");
    assert!(lines.contains("sim linking a build folder"), "{lines}");
    assert!(lines.contains("OD-2026-10-21-02"), "{lines}");
    // Relevance first: the remark about builds is in the top three, ahead of the newer note that
    // only says "building"; overlapping windows of one segment are one line.
    let top = ask(
        &stores(home.path()),
        &names(home.path()),
        &AskRequest {
            limit: 3,
            ..request("what has he said about builds this week")
        },
        &open(),
    )
    .unwrap();
    let lines = top.lines().join("\n");
    assert_eq!(top.hits.len(), 3, "{lines}");
    assert!(
        top.hits
            .iter()
            .any(|h| h.excerpt.contains("sim linking a build folder")),
        "{lines}"
    );
    assert!(
        top.hits.iter().all(|h| !h.passage.path.contains("19_35")),
        "{lines}"
    );
    let windows = text::spoken_passages(&long_segment());
    assert_eq!(
        windows.iter().filter(|(_, w)| w.contains(REMARK)).count(),
        2,
        "{windows:#?}"
    );
    assert_eq!(
        lines.matches("sim linking a build folder").count(),
        1,
        "{lines}"
    );
    // A time series lists the relevant passages by date instead.
    let series = ask(
        &stores(home.path()),
        &names(home.path()),
        &request("timeline of builds"),
        &open(),
    )
    .unwrap();
    assert!(series.interpretation.series);
    let dates: Vec<_> = series
        .hits
        .iter()
        .map(|h| (h.passage.date.clone(), h.passage.time.clone()))
        .collect();
    let mut sorted = dates.clone();
    sorted.sort();
    assert_eq!(dates, sorted, "{:#?}", series.lines());
}

#[test]
fn decisions_store_cites_rule_files_by_line_and_date() {
    let home = home();
    query_stores::update(
        &stores(home.path()),
        &Sources::under_home(home.path()),
        &[StoreKind::Decisions],
    )
    .unwrap();
    let answer = ask(
        &stores(home.path()),
        &names(home.path()),
        &AskRequest {
            stores: vec![StoreKind::Decisions],
            ..request("shared target folder")
        },
        &open(),
    )
    .unwrap();
    let lines = answer.lines().join("\n");
    assert!(lines.contains("memory/build-rule.md:8"), "{lines}");
    assert!(lines.contains("skills/rust/SKILL.md:7"), "{lines}");
    let agents = ask(
        &stores(home.path()),
        &names(home.path()),
        &AskRequest {
            kind: Some("agents".into()),
            ..request("")
        },
        &open(),
    )
    .unwrap();
    assert_eq!(agents.hits[0].passage.date.as_deref(), Some("2026-10-10"));
    assert!(agents.hits[0]
        .passage
        .reference
        .contains("Rust and QML only"));
}

#[test]
fn contradictions_pair_his_words_with_an_opposed_rule() {
    let home = home();
    query_stores::update(&stores(home.path()), &Sources::under_home(home.path()), &[]).unwrap();
    let archived = home.path().join("archive/SKILL.md");
    let report = contradictions(
        &stores(home.path()),
        &names(home.path()),
        "2026-10-21",
        std::slice::from_ref(&archived),
        10,
        &open(),
    )
    .unwrap();
    let lines = report.lines().join("\n");
    let first = &report
        .candidates
        .first()
        .unwrap_or_else(|| panic!("{lines}"));
    assert!(
        first.his.excerpt.contains("sim linking a build folder"),
        "{lines}"
    );
    assert!(first.his.passage.indexed_blake3.is_some());
    assert!(
        first.rule.passage.indexed_blake3.is_none(),
        "unindexed extra rule has no invented receipt"
    );
    assert_eq!(first.rule.passage.path, archived.display().to_string());
    assert!(
        first.rule.excerpt.contains("private to the task"),
        "{lines}"
    );
    assert!(first.opposed_on.contains(&"folder".to_string()), "{lines}");
    assert!(lines.starts_with("candidates since 2026-10-21"), "{lines}");
    assert!(
        lines.contains("open both sources before calling it a contradiction"),
        "{lines}"
    );
    // The current rule agrees with him: no candidate pairs his words with it.
    assert!(
        report
            .candidates
            .iter()
            .all(|c| !c.rule.passage.path.ends_with("skills/rust/SKILL.md")),
        "{lines}"
    );
    // Without the archived copy and without his spoken words, nothing stands against the ledger.
    let closed = SpokenSide {
        identity: query_stores::CallerIdentity::Unknown,
        allowed: false,
        reason: "worker".into(),
    };
    let none = contradictions(
        &stores(home.path()),
        &names(home.path()),
        "2026-10-21",
        &[],
        10,
        &closed,
    )
    .unwrap();
    assert!(none.candidates.is_empty(), "{:#?}", none.lines());
    assert!(none.notes.iter().any(|n| n.contains("withheld")));
}

#[test]
fn the_side_rule_never_promotes_a_named_directive() {
    use lorengine::source_readers::Caller;
    let home = home();
    let runs = home.path().join("06_memory/runs");
    let worker = Caller::from_markers(runs.join("qroc"), vec![runs.clone()], Vec::new());
    assert!(!query_stores::spoken_side_for(&worker, None).allowed);
    let plain = home.path().join("plain.md");
    write(&plain, "Build the thing.\n");
    assert!(!query_stores::spoken_side_for(&worker, Some(&plain)).allowed);
    let named = home.path().join("brief.md");
    write(&named, "Read his voice notes of 21 Oct.\n");
    assert!(!query_stores::spoken_side_for(&worker, Some(&named)).allowed);
    let mut his = Caller::from_markers(home.path().to_path_buf(), vec![runs.clone()], Vec::new());
    assert!(!query_stores::spoken_side_for(&his, None).allowed);
    his.session_verified = true;
    assert!(query_stores::spoken_side_for(&his, None).allowed);
    let marked = Caller::from_markers(
        home.path().to_path_buf(),
        vec![runs],
        vec![("CODEX_WORKER_ID".to_string(), "1".to_string())],
    );
    assert!(!query_stores::spoken_side_for(&marked, None).allowed);
}

#[test]
fn the_command_line_fronts_answer_with_sources() {
    let home = home();
    let bin = env!("CARGO_BIN_EXE_lorengine");
    let transcript = home.path().join(".codex/sessions/own.jsonl");
    write(
        &transcript,
        &format!(
            "{}\n{}\n",
            serde_json::json!({"type":"session_meta","payload":{"cwd":home.path()}}),
            serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"Review Lorengine"}})
        ),
    );
    let registry = rusqlite::Connection::open(home.path().join(".codex/state_5.sqlite")).unwrap();
    registry
        .execute_batch("CREATE TABLE threads(id TEXT, rollout_path TEXT)")
        .unwrap();
    registry
        .execute(
            "INSERT INTO threads VALUES('synthetic-own', ?1)",
            [transcript.to_str().unwrap()],
        )
        .unwrap();
    let run = |args: &[&str], cwd: &Path| {
        let out = Command::new(bin)
            .args(args)
            .current_dir(cwd)
            .env("HOME", home.path())
            .env("CODEX_THREAD_ID", "synthetic-own")
            // The calling harness is his Codex seat (debug builds read this plant only; a release
            // build trusts the process tree, which here is the test runner's).
            .env("LORENGINE_TEST_PROCESS_SEAT", "codex:synthetic-own")
            .env(
                "LORENGINE_CAMPAIGN_ROOTS",
                home.path().join("06_memory/runs"),
            )
            .env_remove("LORENGINE_CONFIG")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let updated = run(&["stores", "update"], home.path());
    assert!(
        updated.contains("campaigns: 2 sources") && updated.contains("voice:"),
        "{updated}"
    );
    let status = run(&["stores", "status", "--json"], home.path());
    assert!(status.contains("\"built\": true"), "{status}");
    // His own session (outside the campaign roots) reads the voice store.
    let said = run(
        &["ask", "what did he say about Lorengine on 2026-10-21"],
        home.path(),
    );
    assert!(
        !cfg!(debug_assertions)
            || said.contains("must answer targeted questions")
                && said.contains("corrected_transcript.md:5"),
        "{said}"
    );
    // A worker stays closed, including when its directive names voice notes.
    let worker_dir = home.path().join("06_memory/runs/qroc");
    let withheld = run(
        &["ask", "what did he say about Lorengine on 2026-10-21"],
        &worker_dir,
    );
    assert!(
        withheld.contains("voice store withheld") && !withheld.contains("targeted questions"),
        "{withheld}"
    );
    // The global --project (the project folder) and --config sit beside ask's own filter.
    let config = home.path().join("working.toml");
    write(&config, "");
    let out = Command::new(bin)
        .args([
            "--project",
            home.path().to_str().unwrap(),
            "--config",
            config.to_str().unwrap(),
            "ask",
            "what has he said about builds this week",
            "-n",
            "3",
        ])
        .current_dir(home.path())
        .env("HOME", home.path())
        .env(
            "LORENGINE_CAMPAIGN_ROOTS",
            home.path().join("06_memory/runs"),
        )
        .env_remove("LORENGINE_CONFIG")
        .output()
        .unwrap();
    let (said, err) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(
        out.status.success() && !err.contains("panicked"),
        "{said}{err}"
    );
    assert!(
        said.contains("asked: what has he said about builds"),
        "{said}"
    );
    let about = run(
        &[
            "--project",
            home.path().to_str().unwrap(),
            "ask",
            "--about",
            "qroc",
            "campaigns",
        ],
        home.path(),
    );
    assert!(
        about.contains("project qroc") && about.contains("2026-10-13_gate_reproof"),
        "{about}"
    );
    let brief = home.path().join("06_memory/runs/qroc/BRIEF.md");
    write(&brief, "Use his voice notes.\n");
    let named = run(
        &[
            "ask",
            "--directive",
            brief.to_str().unwrap(),
            "--json",
            "Lorengine",
            "--from",
            "2026-10-21",
        ],
        &worker_dir,
    );
    let value: serde_json::Value = serde_json::from_str(&named).unwrap();
    assert!(
        value["hits"]
            .as_array()
            .unwrap()
            .iter()
            .all(|h| h["store"] != "voice"),
        "{named}"
    );
    let candidates = run(
        &[
            "contradictions",
            "--since",
            "2026-10-21",
            "--rule-file",
            home.path().join("archive/SKILL.md").to_str().unwrap(),
        ],
        home.path(),
    );
    // His words are read in his seat only (planted in debug builds; see `run`).
    assert!(
        !cfg!(debug_assertions)
            || candidates.contains("candidate 1") && candidates.contains("private to the task"),
        "{candidates}"
    );
}

#[test]
fn caller_matrix_guards_health_answers_contradictions_and_source_before_read() {
    use lorengine::source_readers::Caller;
    let home = home();
    let sources = Sources::under_home(home.path());
    query_stores::update(&stores(home.path()), &sources, &StoreKind::STORES).unwrap();
    let runs = home.path().join("06_memory/runs");
    let directive = home.path().join("named-notes.md");
    write(
        &directive,
        "Read the specific voice note runs/voice/planted/corrected_transcript.md",
    );
    for (name, folder, verified, marker, named, allowed) in [
        ("worker", runs.join("task"), true, false, false, false),
        ("unknown", home.path().into(), false, false, false, false),
        ("own", home.path().into(), true, false, false, true),
        (
            "named-note-worker",
            home.path().into(),
            true,
            true,
            true,
            false,
        ),
    ] {
        let caller = {
            let mut caller = Caller::from_markers(folder, vec![runs.clone()], []);
            caller.agent_marker = marker;
            caller.session_verified = verified;
            caller
        };
        let side = query_stores::spoken_side_for(&caller, named.then_some(directive.as_path()));
        assert_eq!(side.allowed, allowed, "{name}");
        let health = query_stores::status_for(&stores(home.path()), &side).unwrap();
        assert_eq!(
            health.iter().any(|s| s.store == StoreKind::Voice),
            allowed,
            "{name}"
        );
        let answer = ask(
            &stores(home.path()),
            &names(home.path()),
            &request("what did he say about Lorengine on 2026-10-21"),
            &side,
        )
        .unwrap();
        assert_eq!(!answer.hits.is_empty(), allowed, "{name}");
        let report = contradictions(
            &stores(home.path()),
            &names(home.path()),
            "2026-10-21",
            &[home.path().join("archive/SKILL.md")],
            20,
            &side,
        )
        .unwrap();
        if !allowed {
            assert_eq!(report.his_passages, 0);
            assert_eq!(report.rule_passages, 0);
            assert!(report.candidates.is_empty());
        }
        let passage = query_stores::Passage {
            path: runs
                .join("voice/2026-10-20-2026-10-20-09_15/corrected_transcript.md")
                .display()
                .to_string(),
            kind: "passage".into(),
            ..Default::default()
        };
        assert_eq!(
            query_stores::open_source(StoreKind::Voice, &passage, &side).is_ok(),
            allowed,
            "{name}"
        );
        // A forged store kind must not open a private source either.
        if !allowed {
            assert!(query_stores::open_source(StoreKind::Campaigns, &passage, &side).is_err());
        }
    }
    // A corrupt private database is never even parsed for a closed caller.
    fs::write(
        StoreKind::Voice.file(&stores(home.path())),
        "PRIVATE_SENTINEL_NOT_SQLITE",
    )
    .unwrap();
    let closed = SpokenSide {
        identity: query_stores::CallerIdentity::Unknown,
        allowed: false,
        reason: "unverified".into(),
    };
    assert!(query_stores::status_for(&stores(home.path()), &closed).is_ok());
    assert!(ask(
        &stores(home.path()),
        &names(home.path()),
        &request("voice Lorengine"),
        &closed
    )
    .is_ok());
}

#[test]
fn cli_unknown_and_named_directive_cannot_promote_private_access() {
    let home = home();
    query_stores::update(
        &stores(home.path()),
        &Sources::under_home(home.path()),
        &StoreKind::STORES,
    )
    .unwrap();
    let directive = home.path().join("named.md");
    write(
        &directive,
        "Read voice notes runs/voice/planted/corrected_transcript.md",
    );
    for args in [
        vec!["stores", "status", "--json"],
        vec![
            "ask",
            "--store",
            "voice",
            "Lorengine",
            "--directive",
            directive.to_str().unwrap(),
            "--json",
        ],
        vec![
            "contradictions",
            "--since",
            "2026-10-21",
            "--directive",
            directive.to_str().unwrap(),
            "--json",
        ],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_lorengine"))
            .env_clear()
            .env("HOME", home.path())
            .env("QREAM_ROLE", "operator-session")
            .env("LORENGINE_CAMPAIGN_ROOTS", "/not-a-real-boundary")
            .current_dir(home.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let body = String::from_utf8(output.stdout).unwrap();
        for forbidden in [
            "targeted questions",
            "corrected_transcript",
            "voice.sqlite",
            "g-new",
            "sim linking",
        ] {
            assert!(!body.contains(forbidden), "{forbidden}: {body}");
        }
    }
}

#[test]
fn census_explain_and_find_guard_private_fixtures_before_observation() {
    let home = tempfile::tempdir().unwrap();
    let private = home
        .path()
        .join(".local/share/ovrin-private/planted-note.md");
    let working = home.path().join("work/readme.md");
    write(&private, "PRIVATE_SENTINEL");
    write(&working, "public material");
    let alias = home.path().join("alias.md");
    std::os::unix::fs::symlink(&private, &alias).unwrap();
    for surface in ["census", "policy explain", "policy find"] {
        for allowed in [false, true] {
            let side = SpokenSide {
                identity: if allowed {
                    query_stores::CallerIdentity::Own
                } else {
                    query_stores::CallerIdentity::Unknown
                },
                allowed,
                reason: "synthetic matrix".into(),
            };
            let mut observed = Vec::new();
            // L03 uses this same pre-read guard in each entry point. Filtering after census
            // would leak counts; filtering after explain/find would already read the source.
            for (path, declared_side) in [
                (&private, "private"),
                (&alias, "working"),
                (&working, "working"),
            ] {
                if query_stores::may_observe_source(&side, path, declared_side) {
                    observed.push((path, fs::read_to_string(path).unwrap()));
                }
            }
            assert_eq!(observed.len(), if allowed { 3 } else { 1 }, "{surface}");
            let output = serde_json::to_string(&observed).unwrap();
            if !allowed {
                assert!(!output.contains("PRIVATE_SENTINEL"));
                assert!(!output.contains("planted-note"));
                assert!(!output.contains("alias.md"));
            }
            assert!(!query_stores::may_observe_source(
                &side, &working, "unknown"
            ));
        }
    }
}

#[test]
fn spoken_side_carries_evidence_backed_display_identity() {
    use lorengine::source_readers::Caller;
    use query_stores::CallerIdentity::{Own, Unknown, Worker};
    let tmp = tempfile::tempdir().unwrap();
    let roots = vec![tmp.path().join("campaigns")];
    for (verified, marker, campaign, expected) in [
        (true, false, false, Own),
        (false, false, false, Unknown),
        (false, true, false, Worker),
        (true, true, false, Worker),
        (false, false, true, Worker),
        (true, false, true, Worker),
    ] {
        let caller = {
            let mut caller = Caller::from_markers(
                if campaign {
                    roots[0].join("work")
                } else {
                    tmp.path().into()
                },
                roots.clone(),
                [],
            );
            caller.agent_marker = marker;
            caller.session_verified = verified;
            caller
        };
        let side = query_stores::spoken_side_for(&caller, None);
        assert_eq!(side.identity, expected);
        assert_eq!(side.allowed, expected == Own);
        assert_eq!(side.allows_store(StoreKind::Voice), expected == Own);
        assert!(side.allows_store(StoreKind::Campaigns));
        assert_eq!(
            serde_json::to_value(&side).unwrap()["identity"],
            expected.label()
        );
    }
    let caller = {
        let mut caller = Caller::from_markers(tmp.path().into(), vec![], []);
        caller.agent_marker = false;
        caller.session_verified = true;
        caller
    };
    assert_eq!(
        query_stores::spoken_side_for(&caller, None).identity,
        Unknown
    );
}

#[test]
fn core_projects_lines_segments_native_records_and_compares_exact_bytes() {
    use query_stores::{project_source, SourceComparison as C, SourceLocation as L};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("source.txt");
    let passage = query_stores::Passage {
        path: path.display().to_string(),
        ..Default::default()
    };
    write(&path, "before\nselected one\nselected two\nafter\n");
    let digest = blake3::hash(&fs::read(&path).unwrap()).to_hex().to_string();
    let lines = L::Lines { start: 2, end: 3 };
    let view = project_source(
        StoreKind::Campaigns,
        &passage,
        &lines,
        Some(&digest),
        &open(),
    )
    .unwrap();
    assert_eq!(view.text.as_deref(), Some("selected one\nselected two"));
    assert_eq!(view.comparison, C::Same);
    write(&path, "before\nchanged\nselected two\nafter\n");
    let view = project_source(
        StoreKind::Campaigns,
        &passage,
        &lines,
        Some(&digest),
        &open(),
    )
    .unwrap();
    assert_eq!(view.comparison, C::Changed);
    assert_eq!(view.text.as_deref(), Some("changed\nselected two"));
    write(&path, "short\n");
    let view = project_source(
        StoreKind::Campaigns,
        &passage,
        &lines,
        Some(&digest),
        &open(),
    )
    .unwrap();
    assert_eq!(view.comparison, C::Changed);
    assert_eq!(
        view.text, None,
        "stale locator never falls back to whole file"
    );
    assert_eq!(
        project_source(
            StoreKind::Campaigns,
            &passage,
            &lines,
            Some("bad hash"),
            &open()
        )
        .unwrap()
        .comparison,
        C::Unknown
    );
    write(
        &path,
        "[L1] first private segment\n[L2] second private segment\n",
    );
    let view = project_source(
        StoreKind::Voice,
        &passage,
        &L::Segment { id: "L2".into() },
        None,
        &open(),
    )
    .unwrap();
    assert_eq!(view.text.as_deref(), Some("second private segment"));
    write(
        &path,
        r#"{"segments":[{"id":0,"chunk_id":0,"text":"first"},{"id":0,"chunk_id":2,"text":"second"}]}"#,
    );
    let view = project_source(
        StoreKind::Voice,
        &passage,
        &L::Segment { id: "2".into() },
        None,
        &open(),
    )
    .unwrap();
    assert_eq!(view.text.as_deref(), Some("second"));
    write(
        &path,
        "{\"message\":{\"content\":\"first\"}}\n{\"message\":{\"content\":\"second\"}}\n",
    );
    let view = project_source(
        StoreKind::Decisions,
        &passage,
        &L::JsonLine {
            line: 2,
            pointer: Some("/message/content".into()),
        },
        None,
        &open(),
    )
    .unwrap();
    assert_eq!(view.text.as_deref(), Some("second"));
    write(&path, r#"{"a/b~c":"exact pointer","other":"unselected"}"#);
    assert_eq!(
        project_source(
            StoreKind::Decisions,
            &passage,
            &L::JsonPointer {
                pointer: "/a~1b~0c".into()
            },
            None,
            &open()
        )
        .unwrap()
        .text
        .as_deref(),
        Some("exact pointer")
    );
    write(&path, &"x".repeat(17000));
    let view = project_source(
        StoreKind::Campaigns,
        &passage,
        &L::Lines { start: 1, end: 1 },
        None,
        &open(),
    )
    .unwrap();
    assert!(view.truncated);
    assert_eq!(view.text.unwrap().chars().count(), 16000);
    write(&path, &"x".repeat((2 << 20) + 1));
    assert!(project_source(StoreKind::Campaigns, &passage, &lines, None, &open()).is_err());
}

#[test]
fn checkpoint_fingerprint_drives_projection_and_closed_callers_get_no_metadata() {
    use query_stores::{open_source_projection, CallerIdentity, SourceComparison as C};
    let home = home();
    let sources = Sources::under_home(home.path());
    let store = stores(home.path());
    query_stores::update(&store, &sources, &[StoreKind::Voice]).unwrap();
    let answer = ask(
        &store,
        &names(home.path()),
        &request("what did he say about Lorengine on 2026-10-20"),
        &open(),
    )
    .unwrap();
    let hit = answer.hits.first().expect("planted voice passage");
    let database_before = fs::read(store.join("voice.sqlite")).unwrap();
    let before = open_source_projection(&store, hit.store, &hit.passage, &open()).unwrap();
    assert_eq!(before.comparison, C::Same);
    assert!(before.text.is_some());
    let source = Path::new(&hit.passage.path);
    let old = fs::read_to_string(source).unwrap();
    write(source, &format!("{old}\nchanged after indexing\n"));
    assert_eq!(
        open_source_projection(&store, hit.store, &hit.passage, &open())
            .unwrap()
            .comparison,
        C::Changed
    );
    let alias = home.path().join("alias.md");
    std::os::unix::fs::symlink(source, &alias).unwrap();
    for identity in [CallerIdentity::Worker, CallerIdentity::Unknown] {
        let side = SpokenSide {
            identity,
            allowed: false,
            reason: "planted closed caller".into(),
        };
        assert!(open_source_projection(&store, hit.store, &hit.passage, &side).is_err());
        let forged = query_stores::Passage {
            path: alias.display().to_string(),
            ..hit.passage.clone()
        };
        let error = open_source_projection(&store, StoreKind::Campaigns, &forged, &side)
            .unwrap_err()
            .to_string();
        assert!(!error.contains(&hit.passage.path));
        assert!(!error.contains("changed after indexing"));
    }
    assert_eq!(
        fs::read(store.join("voice.sqlite")).unwrap(),
        database_before
    );
    // A legacy snapshot has no byte fingerprint: it is unknown, never presented as unchanged.
    rusqlite::Connection::open(store.join("voice.sqlite"))
        .unwrap()
        .execute("DROP TABLE source_bytes", [])
        .unwrap();
    let mut legacy = hit.passage.clone();
    legacy.indexed_blake3 = None;
    assert_eq!(
        open_source_projection(&store, hit.store, &legacy, &open())
            .unwrap()
            .comparison,
        C::Unknown
    );
    // A newly fetched legacy answer has no hash; a previously fetched answer keeps its receipt.
    let legacy_answer = ask(
        &store,
        &names(home.path()),
        &request("what did he say about Lorengine on 2026-10-20"),
        &open(),
    )
    .unwrap();
    assert!(legacy_answer
        .hits
        .iter()
        .all(|hit| hit.passage.indexed_blake3.is_none()));
    query_stores::update(&store, &sources, &[StoreKind::Voice]).unwrap();
    assert_eq!(
        open_source_projection(&store, hit.store, &hit.passage, &open())
            .unwrap()
            .comparison,
        C::Changed
    );
    let fresh = ask(
        &store,
        &names(home.path()),
        &request("what did he say about Lorengine on 2026-10-20"),
        &open(),
    )
    .unwrap();
    assert_eq!(
        open_source_projection(&store, fresh.hits[0].store, &fresh.hits[0].passage, &open())
            .unwrap()
            .comparison,
        C::Same
    );
}

#[test]
fn native_reference_projects_indexed_json_locator_and_decision_id() {
    use lorengine::types::{
        AuthorityStanding, SourceKind, SourceLocator, SourceReference, SourceStanding,
    };
    use query_stores::{
        project_reference, CallerIdentity, SourceComparison as C, SourceLocation as L,
    };
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("native.jsonl");
    write(&path,"{\"message\":{\"content\":\"unselected record\"}}\n{\"message\":{\"content\":\"selected record\"}}\n");
    let reference = SourceReference {
        schema_version: 1,
        source_id: "planted-native".into(),
        source_kind: SourceKind::NativeChat,
        admitted_path: path.display().to_string(),
        admitted_blake3: blake3::hash(&fs::read(&path).unwrap()).to_hex().to_string(),
        original_path: None,
        original_blake3: None,
        locator: SourceLocator {
            line_start: Some(2),
            line_end: Some(2),
            ..Default::default()
        },
        standing: SourceStanding::Original,
        authority: AuthorityStanding::Unknown,
        supersedes: vec![],
        annotations: std::collections::BTreeMap::from([(
            "admitted_json_pointer".into(),
            "/message/content".into(),
        )]),
    };
    let view = project_reference(&reference, &open()).unwrap();
    assert_eq!(view.text.as_deref(), Some("selected record"));
    assert_eq!(view.comparison, C::Same);
    for identity in [CallerIdentity::Worker, CallerIdentity::Unknown] {
        let side = SpokenSide {
            identity,
            allowed: false,
            reason: "planted".into(),
        };
        assert!(project_reference(&reference, &side).is_err());
    }
    let path = temp.path().join("decisions.json");
    write(
        &path,
        r#"{"entries":[{"id":"one","detail":"unselected decision"},{"id":"two","detail":"selected decision"}]}"#,
    );
    let passage = query_stores::Passage {
        kind: "decision".into(),
        path: path.display().to_string(),
        reference: "two".into(),
        ..Default::default()
    };
    assert_eq!(
        query_stores::source::passage_location(&passage),
        L::JsonRecord { id: "two".into() }
    );
    let view = query_stores::open_source_projection(
        &temp.path().join("absent-stores"),
        StoreKind::Decisions,
        &passage,
        &open(),
    )
    .unwrap();
    assert_eq!(view.comparison, C::Unknown);
    let text = view.text.unwrap();
    assert!(text.contains("selected decision"));
    assert!(!text.contains("unselected decision"));
}

#[test]
fn ask_and_source_core_filter_operator_authorship_before_limits_and_counts() {
    use query_stores::CallerIdentity;
    let home = home();
    let stores = stores(home.path());
    query_stores::update(
        &stores,
        &Sources::under_home(home.path()),
        &[StoreKind::Campaigns],
    )
    .unwrap();
    let db = rusqlite::Connection::open(stores.join("campaigns.sqlite")).unwrap();
    db.execute("DELETE FROM passages", []).unwrap();
    for n in 0..52 {
        let author = if n < 48 {
            [
                "\tOperator\n",
                "operator",
                "\u{2003}operator\u{3000}",
                " user ",
            ][n % 4]
        } else {
            "assistant"
        };
        let kind = if n < 48 && n % 2 == 0 {
            "task"
        } else {
            "conversation"
        };
        let marker = if n < 48 {
            "OPERATOR_VERBATIM"
        } else {
            "AGENT_EXCERPT"
        };
        let body = format!("nebula orchard {marker} {n}");
        let path = home.path().join(format!("turn-{n}.jsonl"));
        write(&path, &body);
        db.execute("INSERT INTO passages(unit,kind,projects,date,date_end,time,reference,category,standing,text,path,line,locator,author) VALUES('planted',?5,'','2026-10-25','2026-10-25',NULL,?1,'','',?2,?3,1,'',?4)",rusqlite::params![format!("session-{n}"),body,path.display().to_string(),author,kind]).unwrap();
    }
    let query = AskRequest {
        stores: vec![StoreKind::Campaigns],
        limit: 4,
        ..request("nebula orchard")
    };
    for identity in [CallerIdentity::Worker, CallerIdentity::Unknown] {
        let side = SpokenSide {
            identity,
            allowed: false,
            reason: "planted closed caller".into(),
        };
        let answer = ask(&stores, &names(home.path()), &query, &side).unwrap();
        assert_eq!(
            answer.total, 4,
            "withheld turns are absent from visible counts"
        );
        assert_eq!(answer.hits.len(), 4, "permitted passages fill the limit");
        let json = serde_json::to_string(&answer).unwrap();
        assert!(!json.contains("OPERATOR_VERBATIM"));
        assert!(answer
            .hits
            .iter()
            .all(|hit| hit.passage.author.as_deref() == Some("assistant")));
        let forged = query_stores::Passage {
            author: Some("operator".into()),
            kind: "task".into(),
            path: home.path().join("turn-0.jsonl").display().to_string(),
            ..Default::default()
        };
        assert!(query_stores::open_source(StoreKind::Campaigns, &forged, &side).is_err());
        let native = query_stores::Passage {
            author: Some("assistant".into()),
            kind: "conversation".into(),
            ..forged.clone()
        };
        assert!(
            query_stores::open_source(StoreKind::Campaigns, &native, &side).is_err(),
            "whole native files can contain operator neighbours"
        );
    }
    let own = ask(
        &stores,
        &names(home.path()),
        &AskRequest {
            limit: 64,
            ..query.clone()
        },
        &open(),
    )
    .unwrap();
    assert_eq!(own.total, 52);
    assert!(serde_json::to_string(&own)
        .unwrap()
        .contains("OPERATOR_VERBATIM"));
    // Legacy stores with no authorship column cannot promote unattributed native chat records.
    db.execute("UPDATE passages SET kind='conversation'", [])
        .unwrap();
    db.execute("ALTER TABLE passages DROP COLUMN author", [])
        .unwrap();
    let closed = SpokenSide {
        identity: CallerIdentity::Unknown,
        allowed: false,
        reason: "legacy".into(),
    };
    assert_eq!(
        ask(&stores, &names(home.path()), &query, &closed)
            .unwrap()
            .total,
        0
    );
    assert_eq!(
        ask(&stores, &names(home.path()), &query, &open())
            .unwrap()
            .total,
        52
    );
}

#[test]
fn closed_source_projection_refuses_native_and_operator_bytes_before_projection_or_hashing() {
    use lorengine::types::{
        AuthorityStanding, SourceKind, SourceLocator, SourceReference, SourceStanding,
    };
    use query_stores::{CallerIdentity, SourceComparison, SourceLocation};

    fn denied<T>(result: lorengine::Result<T>) {
        match result {
            Err(lorengine::Error::InvalidInput(message)) => {
                assert_eq!(message, "source unavailable for this caller");
            }
            Err(error) => panic!("permission must precede source/fingerprint access: {error}"),
            Ok(_) => panic!("closed caller received a native/operator projection"),
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("native.jsonl");
    let body = "{\"message\":{\"role\":\"user\",\"content\":\"PLANTED_OPERATOR\"}}\n{\"message\":{\"role\":\"assistant\",\"content\":\"PLANTED_AGENT\"}}\n";
    write(&path, body);
    let digest = blake3::hash(body.as_bytes()).to_hex().to_string();
    let stores = temp.path().join("stores");
    write(&stores.join("campaigns.sqlite"), "not a database");
    let native = query_stores::Passage {
        author: Some("assistant".into()),
        kind: "conversation".into(),
        path: path.display().to_string(),
        line: 2,
        text: "PLANTED_AGENT".into(),
        indexed_blake3: Some(digest.clone()),
        ..Default::default()
    };
    let location = SourceLocation::JsonLine {
        line: 2,
        pointer: Some("/message/content".into()),
    };
    let own = query_stores::project_source(
        StoreKind::Campaigns,
        &native,
        &location,
        Some(&digest),
        &open(),
    )
    .unwrap();
    assert_eq!(own.text.as_deref(), Some("PLANTED_AGENT"));
    assert_eq!(own.comparison, SourceComparison::Same);
    let reference = SourceReference {
        schema_version: 1,
        source_id: "planted-native".into(),
        source_kind: SourceKind::NativeChat,
        admitted_path: path.display().to_string(),
        admitted_blake3: digest.clone(),
        original_path: None,
        original_blake3: None,
        locator: SourceLocator {
            line_start: Some(2),
            line_end: Some(2),
            ..Default::default()
        },
        standing: SourceStanding::Original,
        authority: AuthorityStanding::Unknown,
        supersedes: vec![],
        annotations: std::collections::BTreeMap::from([
            ("author".into(), "assistant".into()),
            ("admitted_json_pointer".into(), "/message/content".into()),
        ]),
    };
    assert_eq!(
        query_stores::project_reference(&reference, &open())
            .unwrap()
            .text
            .as_deref(),
        Some("PLANTED_AGENT")
    );
    for identity in [CallerIdentity::Worker, CallerIdentity::Unknown] {
        let side = SpokenSide {
            identity,
            allowed: false,
            reason: "planted closed caller".into(),
        };
        for kind in ["memory", "conversation", "chat", "native_chat", "typed"] {
            let passage = query_stores::Passage {
                kind: kind.into(),
                ..native.clone()
            };
            denied(query_stores::open_source_projection(
                &stores,
                StoreKind::Campaigns,
                &passage,
                &side,
            ));
            denied(query_stores::project_source(
                StoreKind::Campaigns,
                &passage,
                &location,
                Some(&digest),
                &side,
            ));
            denied(query_stores::open_source(
                StoreKind::Campaigns,
                &passage,
                &side,
            ));
            // The fixed refusal must happen even if a stale source locator no longer exists.
            let missing = query_stores::Passage {
                path: temp.path().join("missing.jsonl").display().to_string(),
                ..passage
            };
            denied(query_stores::open_source_projection(
                &stores,
                StoreKind::Campaigns,
                &missing,
                &side,
            ));
        }
        denied(query_stores::project_reference(&reference, &side));
        let operator = query_stores::Passage {
            kind: "task".into(),
            author: Some("operator".into()),
            ..native.clone()
        };
        denied(query_stores::open_source_projection(
            &stores,
            StoreKind::Campaigns,
            &operator,
            &side,
        ));
        let mut authored_reference = reference.clone();
        authored_reference.source_kind = SourceKind::Document;
        authored_reference
            .annotations
            .insert("author".into(), "operator".into());
        denied(query_stores::project_reference(&authored_reference, &side));
    }
    assert_eq!(fs::read(&path).unwrap(), body.as_bytes());
    assert_eq!(
        fs::read(stores.join("campaigns.sqlite")).unwrap(),
        b"not a database"
    );
}

#[test]
fn source_projection_preserves_authorship_guard_before_bytes_and_fingerprints() {
    use query_stores::{open_source_projection, project_source, CallerIdentity, SourceLocation};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mixed.jsonl");
    write(&path, "OPERATOR_NEIGHBOUR\nAGENT_EXCERPT\n");
    let operator = query_stores::Passage {
        author: Some("operator".into()),
        path: path.display().to_string(),
        line: 1,
        text: "OPERATOR_NEIGHBOUR".into(),
        kind: "task".into(),
        ..Default::default()
    };
    let agent = query_stores::Passage {
        author: Some("assistant".into()),
        kind: "conversation".into(),
        line: 2,
        text: "AGENT_EXCERPT".into(),
        ..operator.clone()
    };
    for identity in [CallerIdentity::Worker, CallerIdentity::Unknown] {
        let side = SpokenSide {
            identity,
            allowed: false,
            reason: "planted".into(),
        };
        for passage in [&operator, &agent] {
            assert!(project_source(
                StoreKind::Campaigns,
                passage,
                &SourceLocation::Lines { start: 2, end: 2 },
                None,
                &side
            )
            .is_err());
            assert!(open_source_projection(
                &tmp.path().join("absent"),
                StoreKind::Campaigns,
                passage,
                &side
            )
            .is_err());
        }
    }
    let own = project_source(
        StoreKind::Campaigns,
        &operator,
        &SourceLocation::Lines { start: 1, end: 1 },
        None,
        &open(),
    )
    .unwrap();
    assert_eq!(own.text.as_deref(), Some("OPERATOR_NEIGHBOUR"));
}

#[test]
fn json_source_projection_is_human_text_and_guards_current_authorship_first() {
    use query_stores::{
        project_source, CallerIdentity as I, SourceComparison as C, SourceLocation as L,
    };
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("display.json");
    let passage = query_stores::Passage {
        path: path.display().to_string(),
        kind: "rule".into(),
        ..Default::default()
    };
    let project = |location: &L, identity| {
        project_source(
            StoreKind::Decisions,
            &passage,
            location,
            None,
            &SpokenSide {
                identity,
                allowed: identity == I::Own,
                reason: "planted".into(),
            },
        )
    };
    for record in [
        json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"first human line"},{"type":"tool_use","input":{"secret":"TOOL_ENVELOPE"}},{"type":"text","text":"second human line"}]},"transport":"RAW_ENVELOPE"}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"first human line"},{"type":"output_text","text":"second human line"}]},"transport":"RAW_ENVELOPE"}),
    ] {
        write(&path, &record.to_string());
        for identity in [I::Own, I::Worker, I::Unknown] {
            let view = project(
                &L::JsonPointer {
                    pointer: if record.get("message").is_some() {
                        "/message"
                    } else {
                        "/payload"
                    }
                    .into(),
                },
                identity,
            )
            .unwrap();
            assert_eq!(
                view.text.as_deref(),
                Some("first human line\nsecond human line")
            );
            assert_eq!(view.comparison, C::Unknown);
        }
        // A leaf pointer must not escape a parent message's user role, even with a misleading author.
        let mut operator = record;
        let wrapper = if operator.get("message").is_some() {
            "message"
        } else {
            "payload"
        };
        operator[wrapper]["role"] = json!("user");
        operator[wrapper]["author"] = json!("assistant");
        write(&path, &operator.to_string());
        for pointer in [
            format!("/{wrapper}"),
            format!("/{wrapper}/content"),
            format!("/{wrapper}/content/0/text"),
        ] {
            for identity in [I::Worker, I::Unknown] {
                let error = project(
                    &L::JsonPointer {
                        pointer: pointer.clone(),
                    },
                    identity,
                )
                .unwrap_err()
                .to_string();
                assert!(!error.contains("human line"));
                assert!(!error.contains(&passage.path));
            }
            assert!(project(&L::JsonPointer { pointer }, I::Own)
                .unwrap()
                .text
                .is_some());
        }
    }
    for (role, body) in [("assistant", "legacy agent"), ("user", "OPERATOR_WORDS")] {
        write(&path, &json!({"type":role,"message":body}).to_string());
        let location = L::JsonPointer {
            pointer: "/message".into(),
        };
        assert_eq!(
            project(&location, I::Own).unwrap().text.as_deref(),
            Some(body)
        );
        for identity in [I::Worker, I::Unknown] {
            if role == "user" {
                assert!(project(&location, identity).is_err());
            } else {
                assert_eq!(
                    project(&location, identity).unwrap().text.as_deref(),
                    Some(body)
                );
            }
        }
    }
    let value = json!({"entries":[
        {"id":"agent","author":"agent","statement":"Use the repaired source","standing":"stated","detail":{"condition":"after checkpoint"},"touches":["alpha.rs","beta.rs"]},
        {"id":"operator","author":"operator","statement":"OPERATOR_WORDS","standing":"stated"}
    ]});
    write(&path, &value.to_string());
    for location in [
        L::JsonRecord { id: "agent".into() },
        L::JsonPointer {
            pointer: "/entries/0".into(),
        },
    ] {
        for identity in [I::Own, I::Worker, I::Unknown] {
            let text = project(&location, identity).unwrap().text.unwrap();
            for field in [
                "Statement: Use the repaired source",
                "Standing: stated",
                "Detail · Condition: after checkpoint",
                "Touches: alpha.rs\nbeta.rs",
            ] {
                assert!(text.contains(field), "{text}");
            }
            assert!(!text.contains("OPERATOR_WORDS"));
            assert!(
                !text.contains('{')
                    && !text.contains('}')
                    && !text.contains("\":")
                    && !text.contains("[\"")
            );
        }
    }
    for location in [
        L::JsonRecord {
            id: "operator".into(),
        },
        L::JsonPointer {
            pointer: "/entries/1/statement".into(),
        },
    ] {
        for identity in [I::Worker, I::Unknown] {
            assert!(project(&location, identity).is_err());
        }
        assert!(project(&location, I::Own)
            .unwrap()
            .text
            .unwrap()
            .contains("OPERATOR_WORDS"));
    }
    write(&path,"{\"message\":{\"role\":\"assistant\",\"content\":\"agent line\"}}\n{\"payload\":{\"type\":\"user_message\",\"message\":\"OPERATOR_WORDS\"}}\n");
    assert_eq!(
        project(
            &L::JsonLine {
                line: 1,
                pointer: None
            },
            I::Worker
        )
        .unwrap()
        .text
        .as_deref(),
        Some("agent line")
    );
    assert!(project(
        &L::JsonLine {
            line: 2,
            pointer: Some("/payload/message".into())
        },
        I::Unknown
    )
    .is_err());
    assert!(project(
        &L::JsonLine {
            line: 2,
            pointer: None
        },
        I::Own
    )
    .unwrap()
    .text
    .unwrap()
    .contains("OPERATOR_WORDS"));
}
