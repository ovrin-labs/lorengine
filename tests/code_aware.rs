//! Code and scripts found by what a question would name: a script whose text shares little
//! wording with the question is reached through its path, header and declared names; a question
//! about nothing in the code finds none; a question put to another collection gets no code.
use lorengine::light_store::LightStore;
use lorengine::query_stores::{
    ask::{ask_in, AskRequest},
    collections::Indexes,
    text::{self, Names},
    CallerIdentity, SpokenSide, StoreKind,
};
use serde_json::json;
use std::{fs, path::Path};

const BUILD_SLOT: &str = "#!/usr/bin/env bash\n# build-slot CMD... — runs a heavy build or test in one of the machine's shared build slots, so builds\n# across all campaigns take turns: at most BUILD_SLOTS (default 2) at once.\nn=${BUILD_SLOTS:-2}\nfor i in $(seq 1 $n); do flock -n 9 && exec \"$@\"; done\n";
const OTHER: &str =
    "#!/bin/sh\n# desk-call — plays a track and records whether it was heard.\npaplay track.ogg\n";

fn plant(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    drop(LightStore::open(path).unwrap());
    let db = rusqlite::Connection::open(path).unwrap();
    for (id, file, content) in [
        ("slot", ".local/bin/build-slot", BUILD_SLOT),
        ("desk", ".local/bin/desk-call", OTHER),
    ] {
        db.execute(
            "INSERT INTO files VALUES(?1,?2)",
            [
                file,
                &json!({"path": file, "corpus": "project"}).to_string(),
            ],
        )
        .unwrap();
        let chunk = json!({
            "id": id, "content_hash": blake3::hash(content.as_bytes()).to_hex().to_string(),
            "file_path": file, "corpus": "project", "chunk_type": "code", "language": "shell",
            "symbol": null, "section_headers": [], "content": "", "line_start": 1, "line_end": 5,
            "modified_at_unix_ms": 1_792_000_000_000i64, "indexed_at_unix_ms": 1_792_000_000_000i64,
            "session_id": null, "turn_start": null, "turn_end": null, "metadata": {}
        });
        db.execute(
            "INSERT INTO chunks VALUES(?1,?2,?3,?4,?5)",
            rusqlite::params![
                id,
                chunk["content_hash"].as_str().unwrap(),
                file,
                content,
                chunk.to_string()
            ],
        )
        .unwrap();
    }
    drop(db);
    let store = LightStore::open(path).unwrap();
    store.sync_code_terms().unwrap();
    // A second checkpoint changes nothing.
    store.sync_code_terms().unwrap();
}

fn asked(home: &Path, question: &str, stores: &[StoreKind]) -> Vec<String> {
    let index = home.join("index/light.sqlite");
    let indexes = Indexes {
        working: Some(index),
        root: home.to_path_buf(),
        sessions: None,
        typed: false,
    };
    let side = SpokenSide {
        identity: CallerIdentity::Worker,
        allowed: false,
        reason: "planted".into(),
    };
    let answer = ask_in(
        &home.join(".lorengine/stores"),
        &indexes,
        &Names::from_names(&[]),
        &AskRequest {
            question: question.into(),
            stores: stores.to_vec(),
            limit: 10,
            today: text::parse_iso("2026-10-31"),
            ..Default::default()
        },
        &side,
    )
    .unwrap();
    answer
        .hits
        .iter()
        .filter(|h| h.passage.kind == "code")
        .map(|h| h.passage.path.clone())
        .collect()
}

#[test]
fn a_script_is_found_by_its_names_and_only_when_the_question_is_about_them() {
    let home = tempfile::tempdir().unwrap();
    plant(&home.path().join("index/light.sqlite"));
    let found = asked(
        home.path(),
        "what limits how many builds run at once on the machine",
        &[],
    );
    assert_eq!(
        found.first().map(String::as_str),
        Some(home.path().join(".local/bin/build-slot").to_str().unwrap()),
        "{found:?}"
    );
    assert!(!found.iter().any(|p| p.ends_with("desk-call")), "{found:?}");
    assert!(asked(home.path(), "zorblax quantum teapot ledger", &[]).is_empty());
    assert!(asked(
        home.path(),
        "what limits how many builds run at once on the machine",
        &[StoreKind::Campaigns]
    )
    .is_empty());
}
