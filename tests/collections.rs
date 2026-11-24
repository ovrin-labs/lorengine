//! The namespace and sessions collections on a planted home folder: the same answers from the
//! library and `ask --json`, the caller matrix on planted entries of his, the current source
//! over its shadow, sources opened in place, and the answer saved as one file for an agent.
use lorengine::query_stores::{
    self,
    ask::{ask_in, Answer, AskRequest},
    collections::Indexes,
    handoff,
    text::{self, Names},
    CallerIdentity, SourceComparison, Sources, SpokenSide, StoreKind,
};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

mod planted {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/support/planted_home.rs"
    ));
}
use planted::{home, Home, AGENT, SPEC};

fn side(identity: CallerIdentity) -> SpokenSide {
    SpokenSide {
        identity,
        allowed: identity == CallerIdentity::Own,
        reason: "planted".into(),
    }
}

fn names(home: &Home) -> Names {
    Names::load(&Sources::under_home(home.path()).names)
}

fn request(question: &str, stores: &[StoreKind]) -> AskRequest {
    AskRequest {
        question: question.into(),
        stores: stores.to_vec(),
        limit: 20,
        today: text::parse_iso("2026-10-28"),
        ..Default::default()
    }
}

fn answer(home: &Home, who: CallerIdentity, question: &str, stores: &[StoreKind]) -> Answer {
    let side = side(who);
    let indexes = Indexes::for_side(&home.stores(), &side);
    ask_in(
        &home.stores(),
        &indexes,
        &names(home),
        &request(question, stores),
        &side,
    )
    .unwrap()
}

fn tuples(value: &Value) -> Vec<Value> {
    value["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            json!([
                h["store"],
                h["reference"],
                h["path"],
                h["line"],
                h["locator"],
                h["excerpt"],
                h["standing"],
                h["written_by"],
                h["matched"]
            ])
        })
        .collect()
}

#[test]
fn every_collection_answers_the_same_from_the_library_and_ask_json() {
    let home = home();
    // The command line resolves its own caller from this process's environment; the library is
    // given the same resolution, so both read the same collections for the same caller.
    let side = query_stores::spoken_side(None);
    let indexes = Indexes::for_side(&home.stores(), &side);
    let mut populated = 0;
    for (question, store) in [
        (
            "Soliton mobile calendar screen specification",
            StoreKind::Namespace,
        ),
        ("mobile calendar screen specification", StoreKind::Sessions),
        ("mobile calendar screen", StoreKind::Campaigns),
        ("mobile calendar palette", StoreKind::Decisions),
        ("backups nightly", StoreKind::Namespace),
        ("missing zqxv words", StoreKind::Namespace),
    ] {
        let mut asked = request(question, &[store]);
        asked.today = None;
        let shown = ask_in(&home.stores(), &indexes, &names(&home), &asked, &side).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_lorengine"))
            .args([
                "ask",
                question,
                "--json",
                "--store",
                store.name(),
                "--stores-dir",
            ])
            .arg(home.stores())
            .env("HOME", home.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{question}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let cli: Value = serde_json::from_slice(&output.stdout).unwrap();
        let shown = serde_json::to_value(&shown).unwrap();
        assert_eq!(tuples(&shown), tuples(&cli), "{question}");
        assert_eq!(shown["interpretation"], cli["interpretation"], "{question}");
        assert_eq!(shown["total"], cli["total"], "{question}");
        populated += usize::from(!tuples(&shown).is_empty());
    }
    assert!(populated >= 4, "populated comparisons: {populated}");
}

#[test]
fn the_namespace_answers_with_the_current_source_never_its_shadow() {
    let home = home();
    let answer = answer(
        &home,
        CallerIdentity::Worker,
        "Soliton Mobile calendar screen specification",
        &[StoreKind::Namespace],
    );
    assert_eq!(answer.interpretation.stores, vec![StoreKind::Namespace]);
    assert!(!answer.hits.is_empty(), "{:?}", answer.notes);
    let hit = &answer.hits[0];
    assert_eq!(hit.passage.path, home.spec().display().to_string());
    assert_eq!(hit.passage.projects, vec!["soliton"]);
    assert_eq!(hit.passage.standing, "current");
    assert!(
        hit.matched.contains(&"calendar".to_string()),
        "{:?}",
        hit.matched
    );
    assert!(answer
        .hits
        .iter()
        .all(|h| !h.passage.path.contains("/candidate/")));
    // Opened in place through the core's guarded reader, compared with the indexed bytes.
    let worker = side(CallerIdentity::Worker);
    let source =
        query_stores::open_source_projection(&home.stores(), hit.store, &hit.passage, &worker)
            .unwrap();
    assert_eq!(source.comparison, SourceComparison::Same);
    assert!(source.text.unwrap().contains("Day, Three Days, Week"));
    fs::write(home.spec(), format!("{SPEC}\nA new line.\n")).unwrap();
    let changed =
        query_stores::open_source_projection(&home.stores(), hit.store, &hit.passage, &worker)
            .unwrap();
    assert_eq!(changed.comparison, SourceComparison::Changed);
}

#[test]
fn session_references_answer_every_caller_with_agent_words_only() {
    let home = home();
    for who in [
        CallerIdentity::Own,
        CallerIdentity::Worker,
        CallerIdentity::Unknown,
    ] {
        let answer = answer(
            &home,
            who,
            "mobile calendar screen specification",
            &[StoreKind::Sessions],
        );
        let reference = answer
            .hits
            .iter()
            .find(|h| h.passage.kind == "reference")
            .unwrap_or_else(|| panic!("{who:?}: {:?}", answer.notes));
        assert_eq!(reference.written_by, "an assistant");
        // OD-2026-10-29-03: only his seat gets the transcript path and the reopen command.
        let own = who == CallerIdentity::Own;
        if own {
            assert_eq!(
                reference.passage.locator,
                "claude --resume 11111111-2222-3333-4444-555555555555"
            );
        } else {
            assert!(reference.passage.locator.is_empty() && reference.passage.path.is_empty());
        }
        assert_eq!(reference.passage.category, "soliton/2026-10-20_mobile");
        assert_eq!(reference.passage.date.as_deref(), Some("2026-10-20"));
        let opened = query_stores::open_source_projection(
            &home.stores(),
            StoreKind::Sessions,
            &reference.passage,
            &side(who),
        )
        .unwrap();
        let text = opened.text.unwrap();
        assert!(text.contains(AGENT));
        assert_eq!(text.contains("Reopen: claude --resume"), own, "{who:?}");
        assert_eq!(text.contains("Transcript: "), own, "{who:?}");
        assert!(text.contains("02_ovrin/soliton/docs/MOBILE_SCREENS.md (write)"));
        // Only his own session compares his transcript; nobody else touches it.
        if who == CallerIdentity::Own {
            assert_eq!(opened.comparison, SourceComparison::Same);
        } else {
            assert_eq!(opened.comparison, SourceComparison::Unknown);
        }
    }
}

#[test]
fn his_words_reach_his_session_only_and_never_a_saved_file() {
    let home = home();
    let question = "mobile screen calendar wish";
    let all = [
        StoreKind::Namespace,
        StoreKind::Campaigns,
        StoreKind::Voice,
        StoreKind::Decisions,
        StoreKind::Sessions,
    ];
    let own = answer(&home, CallerIdentity::Own, question, &all);
    let text = |a: &Answer| serde_json::to_string(a).unwrap();
    assert!(text(&own).contains("zebrafinch typed"), "{:?}", own.notes);
    assert!(text(&own).contains("zebrafinch spoken"), "{:?}", own.notes);
    let typed = own.hits.iter().find(|h| h.passage.kind == "typed").unwrap();
    // A question naming a project finds his turn that names it.
    let named = answer(
        &home,
        CallerIdentity::Own,
        "Soliton mobile screen calendar wish",
        &[StoreKind::Sessions],
    );
    assert!(named
        .hits
        .iter()
        .any(|h| h.passage.kind == "typed" && h.passage.projects == ["soliton"]));
    // A question naming only the project finds it in every index collection.
    for store in [StoreKind::Namespace, StoreKind::Sessions] {
        let only = answer(&home, CallerIdentity::Own, "Soliton", &[store]);
        assert!(!only.hits.is_empty(), "{store:?}: {:?}", only.notes);
    }
    assert_eq!(typed.written_by, "him");
    assert!(typed.his_words());
    for who in [CallerIdentity::Worker, CallerIdentity::Unknown] {
        let answer = answer(&home, who, question, &all);
        assert!(!text(&answer).contains("zebrafinch"), "{who:?}");
        assert!(answer
            .notes
            .iter()
            .any(|n| n.starts_with("voice store withheld")));
        let status = query_stores::status_for(&home.stores(), &side(who)).unwrap();
        assert!(status.iter().all(|s| s.store != StoreKind::Voice));
        let sessions = status
            .iter()
            .find(|s| s.store == StoreKind::Sessions)
            .unwrap();
        assert!(sessions.path.ends_with("agent.relations.sqlite"));
        // A typed turn's locator never opens for another caller.
        assert!(query_stores::open_source_projection(
            &home.stores(),
            StoreKind::Sessions,
            &typed.passage,
            &side(who)
        )
        .is_err());
        let saved = handoff::save(&home.stores(), &answer, &side(who)).unwrap();
        assert!(!fs::read_to_string(saved).unwrap().contains("zebrafinch"));
    }
    // His own saved file carries his sources as locators only.
    let saved = handoff::save(&home.stores(), &own, &side(CallerIdentity::Own)).unwrap();
    let file = fs::read_to_string(&saved).unwrap();
    assert!(!file.contains("zebrafinch"), "{file}");
    assert!(file.contains("locator only (his own words)"));
    assert!(file.contains("11111111-2222-3333-4444-555555555555.jsonl (record 4)"));
}

#[test]
fn one_saved_file_lists_every_source_an_agent_can_open() {
    let home = home();
    let worker = side(CallerIdentity::Worker);
    let answer = answer(
        &home,
        CallerIdentity::Worker,
        "Soliton Mobile calendar screen specification",
        &[
            StoreKind::Namespace,
            StoreKind::Sessions,
            StoreKind::Campaigns,
        ],
    );
    assert!(answer.hits.len() >= 3, "{:?}", answer.hits.len());
    let saved = handoff::save(&home.stores(), &answer, &worker).unwrap();
    assert_eq!(
        saved.parent().unwrap(),
        home.path().join(".lorengine/handoff")
    );
    let name = saved.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.ends_with("_soliton-mobile-calendar-screen-specification.md"),
        "{name}"
    );
    let file = fs::read_to_string(&saved).unwrap();
    assert!(file.contains("- Question: Soliton Mobile calendar screen specification"));
    assert!(file.contains("- Collections: campaigns, sessions, namespace"));
    // A worker's session reference travels as reference only (OD-2026-10-29-03).
    assert!(
        !file.contains("--resume") && !file.contains(".jsonl"),
        "{file}"
    );
    assert!(file.contains("session claude:11111111-2222-3333-4444-555555555555 (record"));
    // Every other source line names a file that exists and opens.
    let sources: Vec<&str> = file
        .lines()
        .filter_map(|l| l.strip_prefix("- Source: "))
        .collect();
    assert_eq!(sources.len(), answer.hits.len());
    for source in sources
        .into_iter()
        .filter(|s| !s.contains("reference only"))
    {
        let path = source.split([':', ' ', ';']).next().unwrap();
        assert!(Path::new(path).is_file(), "{source}");
    }
    // A second save never overwrites the first.
    let again = handoff::save(&home.stores(), &answer, &worker).unwrap();
    assert_ne!(again, saved);
    assert!(saved.is_file() && again.is_file());
}

#[test]
fn index_collections_are_never_built_by_a_store_update() {
    let home = home();
    let before = fs::read(home.path().join(".lorengine/index/light.sqlite")).unwrap();
    for kind in [StoreKind::Namespace, StoreKind::Sessions] {
        assert!(
            query_stores::update(&home.stores(), &Sources::under_home(home.path()), &[kind])
                .is_err()
        );
    }
    assert_eq!(
        before,
        fs::read(home.path().join(".lorengine/index/light.sqlite")).unwrap()
    );
    // An absent index is reported as not built, never as an empty answer of its own.
    let bare = tempfile::tempdir().unwrap();
    let stores = bare.path().join(".lorengine/stores");
    let worker = side(CallerIdentity::Worker);
    let answer = ask_in(
        &stores,
        &Indexes::for_side(&stores, &worker),
        &Names::default(),
        &request("mobile screen", &[StoreKind::Namespace]),
        &worker,
    )
    .unwrap();
    assert!(answer.hits.is_empty());
    assert!(answer
        .notes
        .contains(&"namespace index not built yet: run `lorengine update`".to_string()));
    let status = query_stores::status_for(&stores, &worker).unwrap();
    assert!(status
        .iter()
        .filter(|s| s.store.is_index())
        .all(|s| !s.built));
}

#[test]
fn ask_save_hands_the_same_answer_to_an_agent_in_one_step() {
    let home = home();
    let output = Command::new(env!("CARGO_BIN_EXE_lorengine"))
        .args([
            "ask",
            "Soliton mobile calendar screen specification",
            "--store",
            "namespace,sessions",
            "--save",
            "--stores-dir",
        ])
        .arg(home.stores())
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let told = String::from_utf8(output.stderr).unwrap();
    let path = told
        .trim()
        .strip_prefix("saved for an agent: ")
        .unwrap_or_else(|| panic!("{told}"));
    assert!(path.starts_with(&home.path().join(".lorengine/handoff").display().to_string()));
    let file = fs::read_to_string(path).unwrap();
    assert!(file.contains(&format!("- Source: {}:3", home.spec().display())));
    assert!(file.contains("- Collections: sessions, namespace"));
}
