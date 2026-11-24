use lorengine::{
    embedder::{Embedder, HashingEmbedder},
    instant_hooks::{respond, HookSettings},
    light_store::LightStore,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path};

pub fn fixture(root: &Path, files: usize, per_file: usize) -> std::path::PathBuf {
    std::fs::create_dir_all(root).unwrap();
    let path = root.join("store.sqlite");
    drop(LightStore::open(&path).unwrap());
    let mut db = rusqlite::Connection::open(&path).unwrap();
    let tx = db.transaction().unwrap();
    let embedder = HashingEmbedder::new(64, "lorengine-hashing-v1".into());
    for file in 0..files {
        let source = root.join(format!("source-{file}.txt"));
        tx.execute(
            "INSERT INTO files VALUES(?1,'{}')",
            [source.to_str().unwrap()],
        )
        .unwrap();
        let mut lines = Vec::new();
        for part in 0..per_file {
            let text = match (file,part) {
                (0,0) => "QREAM graph feature yesterday: dependency graph layout lives in graph.rs".to_string(),
                (1,0) => "QREAM graph feature yesterday: we agreed the dependency graph layout in session-fixture".to_string(),
                _ => format!("orchard maintenance {file} segment {part} inventory check and calibrated instruments"),
            };
            lines.push(text.clone());
            let id = format!("file-{file}-chunk-{part}");
            let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
            let chat = file == 1;
            let chunk = json!({"id":id,"content_hash":hash,"file_path":source,
                "corpus":if chat {"conversation"} else {"project"},
                "chunk_type":if chat {"conversation"} else {"document"},
                "language":null,"symbol":null,"section_headers":[],"content":"",
                "line_start":part+1,"line_end":part+1,"modified_at_unix_ms":0,"indexed_at_unix_ms":0,
                "session_id":if chat {Some("session-fixture")} else {None},
                "turn_start":if chat {Some(part+1)} else {None},"turn_end":if chat {Some(part+1)} else {None},
                "metadata":if chat {BTreeMap::from([("layer","typed"),("author","assistant")])} else {BTreeMap::new()},
                "source_reference":null});
            let vector = embedder
                .embed_batch(std::slice::from_ref(&text))
                .unwrap()
                .remove(0);
            tx.execute(
                "INSERT INTO chunks VALUES(?1,?2,?3,?4,?5)",
                rusqlite::params![id, hash, source.to_str().unwrap(), text, chunk.to_string()],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO vectors VALUES(?1,64,'f32-le-v1',?2)",
                rusqlite::params![
                    id,
                    lorengine::light_store::encode_vector(&vector, 64).unwrap()
                ],
            )
            .unwrap();
        }
        std::fs::write(source, lines.join("\n")).unwrap();
    }
    tx.execute("INSERT INTO store_info VALUES(1,1,?1)",[json!({"format_version":1,"generation_id":"fixture","created_at_unix_ms":0,
        "model_identity":"lorengine-hashing-v1","embedding_dimensions":64,"file_count":files,"chunk_count":files*per_file,
        "embedding_count":files*per_file,"source_digest":"generated"}).to_string()]).unwrap();
    tx.commit().unwrap();
    path
}
pub fn settings(path: &Path) -> HookSettings {
    HookSettings {
        enabled: true,
        role: "operator-session".into(),
        qream_task: false,
        native_worker: false,
        working_settings: None,
        private_settings: None,
        working: Some(path.into()),
        private: None,
    }
}
pub fn event() -> Vec<u8> {
    serde_json::to_vec(&json!({"hook_event_name":"UserPromptSubmit","prompt":"remember yesterday's QREAM graph feature"})).unwrap()
}
pub fn entries(response: &Value) -> Vec<Value> {
    response
        .pointer("/hookSpecificOutput/additionalContext")
        .and_then(Value::as_str)
        .and_then(|s| s.split_once('\n'))
        .map(|(_, s)| serde_json::from_str(s).unwrap())
        .unwrap_or_default()
}
#[test]
fn chat_and_code_compete_and_all_entries_are_source_grounded() {
    let tmp = tempfile::tempdir().unwrap();
    let db = fixture(tmp.path(), 2, 1);
    for adapter in ["claude", "codex"] {
        let response = respond(adapter, &event(), &settings(&db));
        println!("{adapter}: {response}");
        let hits = entries(&response);
        assert_eq!(hits.len(), 2);
        assert!(hits
            .iter()
            .any(|h| h["session_id"] == "session-fixture"
                && h["reopen"] == "session:session-fixture"));
        for hit in hits {
            let source = std::fs::read_to_string(hit["path"].as_str().unwrap()).unwrap();
            assert_eq!(
                source
                    .lines()
                    .nth(hit["lines"][0].as_u64().unwrap() as usize - 1)
                    .unwrap(),
                hit["content"]
            );
            assert!(hit["planes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p == "semantic"));
            // The answer carries how much of the subject each passage covers, not padding receipts.
            assert!(hit["about"].as_f64().unwrap() > 0.0);
            assert!(hit.get("padding_receipt").is_none());
        }
    }
}
#[test]
fn agent_store_shares_typed_turns_but_never_spoken_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let db = fixture(tmp.path(), 2, 1);
    let mut s = settings(&db);
    s.working = None;
    s.private = Some(db.clone());
    s.role = "agent-session".into();
    s.native_worker = true;
    let hits = entries(&respond("codex", &event(), &s));
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["side"], "agent");
    let connection = rusqlite::Connection::open(db).unwrap();
    connection.execute("UPDATE chunks SET metadata=json_set(metadata,'$.metadata.layer','spoken') WHERE id='file-1-chunk-0'",[]).unwrap();
    assert!(entries(&respond("codex", &event(), &s)).is_empty());
}
#[test]
fn legacy_archive_padding_and_unknown_embedders_never_attach() {
    for change in [
        "UPDATE chunks SET metadata=json_set(metadata,'$.file_path','project/legacy/a.md')",
        "UPDATE chunks SET metadata=json_set(metadata,'$.metadata.role','archive')",
        "UPDATE chunks SET content='permission is hereby granted all rights reserved'",
        "UPDATE store_info SET manifest=json_set(manifest,'$.model_identity','command:external')",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let db = fixture(tmp.path(), 2, 1);
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute(change, [])
            .unwrap();
        assert!(
            entries(&respond("claude", &event(), &settings(&db))).is_empty(),
            "{change}"
        );
    }
}
#[test]
fn word_forms_match_and_the_entry_cap_holds() {
    // "calibration" finds "calibrated": a word's forms are one subject, found by the word search
    // itself; a passage sharing no subject word is never attached on meaning alone.
    let tmp = tempfile::tempdir().unwrap();
    let db = fixture(tmp.path(), 10, 1);
    let event =
        serde_json::to_vec(&json!({"hook_event_name":"UserPromptSubmit","prompt":"calibration"}))
            .unwrap();
    let hits = entries(&respond("claude", &event, &settings(&db)));
    assert!(!hits.is_empty());
    assert!(hits.len() <= lorengine::instant_hooks::MAX_ENTRIES);
    assert!(hits.iter().all(|h| h["planes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p == "lexical")));
    assert!(hits
        .iter()
        .all(|h| h["content"].as_str().unwrap().contains("calibrated")));
}

#[test]
fn native_launcher_uses_cwd_markers_and_agent_store_not_event_role() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let tmp = tempfile::tempdir().unwrap();
    let private = fixture(&tmp.path().join("private"), 2, 1);
    let agent = fixture(&tmp.path().join("agent"), 2, 1);
    for (roots, marker, expected, count) in [
        (Some(tmp.path().join("other")), false, "agent", 1),
        (Some(tmp.path().to_path_buf()), false, "agent", 1),
        (Some(tmp.path().join("other")), true, "agent", 1),
        (None, false, "agent", 1),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lorengine-instant-hook"));
        command
            .env_clear()
            .current_dir(tmp.path())
            .arg("codex")
            .env("LORENGINE_HOOKS_ENABLED", "1")
            .env("LORENGINE_PRIVATE_STORE", &private)
            .env("LORENGINE_AGENT_STORE", &agent)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if let Some(roots) = roots {
            command.env("LORENGINE_CAMPAIGN_ROOTS", roots);
        }
        if marker {
            command.env("CODEX_AGENT_ID", "");
        }
        let mut child = command.spawn().unwrap();
        child.stdin.take().unwrap().write_all(&event()).unwrap();
        let output = child.wait_with_output().unwrap();
        let hits = entries(&serde_json::from_slice(&output.stdout).unwrap());
        assert_eq!(hits.len(), count);
        assert!(hits.iter().all(|h| h["side"] == expected));
    }
}

#[test]
fn shared_ids_across_stores_keep_both_sources_and_native_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let working = fixture(&tmp.path().join("working"), 2, 1);
    let private = fixture(&tmp.path().join("words"), 2, 1);
    let connection = rusqlite::Connection::open(&private).unwrap();
    connection.execute("UPDATE chunks SET metadata=json_set(metadata,'$.metadata.reopen','native-session-reopen') WHERE id='file-1-chunk-0'",[]).unwrap();
    let mut s = settings(&working);
    s.private = Some(private);
    let hits = entries(&respond("claude", &event(), &s));
    assert_eq!(hits.len(), 4);
    assert!(hits
        .iter()
        .any(|h| h["side"] == "private" && h["reopen"] == "native-session-reopen"));
    assert_eq!(
        hits.iter()
            .filter(|h| h["session_id"] == "session-fixture")
            .count(),
        2
    );
    assert!(
        serde_json::to_vec(&hits).unwrap().len()
            <= lorengine::instant_hooks::MAX_CONTEXT_BYTES - 128
    );
}

#[test]
fn native_chat_reader_indexes_and_retrieves_through_both_fast_planes() {
    use lorengine::source_readers::{read_sources_for, to_index_chunk, Caller, Kind, SourceRoot};
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("session.jsonl");
    std::fs::write(&source,concat!(
        "{\"sessionId\":\"native-fixture\",\"uuid\":\"turn-one\",\"message\":{\"role\":\"user\",\"content\":\"QREAM graph feature yesterday dependency graph layout\"}}\n",
        "{\"sessionId\":\"native-fixture\",\"message\":{\"role\":\"assistant\",\"content\":\"assistant text is not his\"}}\n"
    )).unwrap();
    let caller = {
        let mut caller = Caller::from_markers(tmp.path().into(), vec![tmp.path().into()], []);
        caller.agent_marker = true;
        caller.session_verified = true;
        caller
    };
    let mut withheld = Vec::new();
    read_sources_for(
        &[SourceRoot {
            kind: Kind::Claude,
            path: tmp.path().into(),
        }],
        &caller,
        |c| withheld.push(c),
    );
    assert!(
        withheld.is_empty(),
        "worker readers do not return operator turns"
    );
    let caller = {
        let mut caller =
            Caller::from_markers(tmp.path().into(), vec![tmp.path().join("campaigns")], []);
        caller.agent_marker = false;
        caller.session_verified = true;
        caller
    };
    let mut chunks = Vec::new();
    let census = read_sources_for(
        &[SourceRoot {
            kind: Kind::Claude,
            path: tmp.path().into(),
        }],
        &caller,
        |c| chunks.push(to_index_chunk(&c)),
    );
    assert_eq!(chunks.len(), 1);
    assert_eq!(census.roots.iter().map(|r| r.his_turns).sum::<u64>(), 1);
    let chunk = &chunks[0];
    let db = fixture(&tmp.path().join("index"), 1, 1);
    let vector = HashingEmbedder::new(64, "lorengine-hashing-v1".into())
        .embed_batch(std::slice::from_ref(&chunk.content))
        .unwrap()
        .remove(0);
    let connection = rusqlite::Connection::open(&db).unwrap();
    connection
        .execute("INSERT INTO files VALUES(?1,'{}')", [&chunk.file_path])
        .unwrap();
    connection
        .execute(
            "INSERT INTO chunks VALUES(?1,?2,?3,?4,?5)",
            rusqlite::params![
                chunk.id,
                chunk.content_hash,
                chunk.file_path,
                chunk.content,
                serde_json::to_string(chunk).unwrap()
            ],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO vectors VALUES(?1,64,'f32-le-v1',?2)",
            rusqlite::params![
                chunk.id,
                lorengine::light_store::encode_vector(&vector, 64).unwrap()
            ],
        )
        .unwrap();
    connection.execute("UPDATE store_info SET manifest=json_set(manifest,'$.file_count',2,'$.chunk_count',2,'$.embedding_count',2)",[]).unwrap();
    let hits = entries(&respond("codex", &event(), &settings(&db)));
    let hit = hits
        .iter()
        .find(|h| h["id"] == chunk.id)
        .expect("native chat ranked with code");
    assert_eq!(hit["metadata"]["layer"], "typed");
    assert_eq!(hit["session_id"], "claude:native-fixture");
    assert!(hit["planes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p == "lexical"));
    assert!(hit["planes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p == "semantic"));
    assert_eq!(hit["reopen"], chunk.metadata["reopen"]);
    println!("native typed indexing: 1/1 user turns, 0 assistant turns; hit={hit}");
}

#[test]
fn engine_filters_operator_authorship_for_cli_tui_core() {
    if std::env::var("LORENGINE_PRIVACY_TEST_CHILD").as_deref() != Ok("1") {
        let authority = tempfile::tempdir().unwrap();
        let projects = authority.path().join(".claude/projects/own");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::write(projects.join("owner-session.jsonl"),json!({"type":"user","cwd":authority.path(),"message":{"role":"user","content":"ordinary own question"}}).to_string()).unwrap();
        let test_name = std::thread::current()
            .name()
            .unwrap_or("engine_filters_operator_authorship_for_cli_tui_core")
            .to_owned();
        for own in [false, true] {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .env_clear()
                .args(["--exact", &test_name, "--nocapture"])
                .env("HOME", authority.path())
                .env(
                    "LORENGINE_CAMPAIGN_ROOTS",
                    authority.path().join("campaigns"),
                )
                .env("LORENGINE_PRIVACY_TEST_CHILD", "1");
            if own {
                command
                    .env("CLAUDE_CODE_SESSION_ID", "owner-session")
                    .env("LORENGINE_PRIVACY_TEST_OWN", "1");
            } else {
                command.env("CODEX_WORKER_ID", "planted-worker");
            }
            let out = command.output().unwrap();
            assert!(
                out.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(
                String::from_utf8_lossy(&out.stdout).contains("ENGINE_PRIVACY_CHILD_OK"),
                "child must execute the case"
            );
        }
        return;
    }
    use lorengine::{config::Config, engine::Engine, store::Store, types::QueryOptions};
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("docs")).unwrap();
    std::fs::write(
        tmp.path().join("docs/operator.md"),
        "nebula orchard OPERATOR_VERBATIM nebula orchard nebula orchard",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("docs/agent.md"),
        "nebula orchard AGENT_EXCERPT",
    )
    .unwrap();
    let mut config = Config::default();
    config.embedding.backend = lorengine::config::EmbeddingBackendKind::Hashing;
    config.corpus.roots = vec!["docs".into()];
    config.indexing.store = "light".into();
    let model = HashingEmbedder::new(
        config.embedding.dimensions,
        config.embedding.model_id.clone(),
    );
    let engine = Engine::open_with_embedder(tmp.path(), config, Box::new(model)).unwrap();
    engine.update(&[]).unwrap();
    let db =
        rusqlite::Connection::open(Store::with_backend(tmp.path(), true).light_path()).unwrap();
    db.execute("UPDATE chunks SET metadata=json_set(metadata,'$.metadata.author','operator') WHERE file_path LIKE '%operator.md'",[]).unwrap();
    db.execute("UPDATE chunks SET metadata=json_set(metadata,'$.metadata.author','assistant') WHERE file_path LIKE '%agent.md'",[]).unwrap();
    drop(db);
    // A session id named in the environment is a claim, not a seat: without the harness's own record
    // of the calling process (answers-T03, the V01 privacy finding) the caller is never his seat.
    let _claimed = std::env::var("LORENGINE_PRIVACY_TEST_OWN").as_deref() == Ok("1");
    let own = false;
    assert_eq!(
        lorengine::query_stores::spoken_side(None).identity
            == lorengine::source_readers::CallerIdentity::Own,
        own
    );
    if own {
        let pack = engine
            .query(
                "OPERATOR_VERBATIM",
                QueryOptions {
                    limit: 1,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(
            serde_json::to_string(&pack)
                .unwrap()
                .contains("OPERATOR_VERBATIM"),
            "verified own direct query remains available"
        );
    } else {
        let pack = engine
            .query(
                "nebula orchard",
                QueryOptions {
                    limit: 1,
                    ..Default::default()
                },
            )
            .unwrap();
        let shown = serde_json::to_string(&pack).unwrap();
        assert!(!shown.contains("OPERATOR_VERBATIM"));
        assert!(shown.contains("AGENT_EXCERPT"));
    }
    // The daemon's own environment never promotes an unattributed querying peer.
    let pack = engine
        .query_unattributed(
            "nebula orchard",
            QueryOptions {
                limit: 1,
                ..Default::default()
            },
        )
        .unwrap();
    let shown = serde_json::to_string(&pack).unwrap();
    assert!(!shown.contains("OPERATOR_VERBATIM"));
    assert!(shown.contains("AGENT_EXCERPT"));
    println!("ENGINE_PRIVACY_CHILD_OK");
}
