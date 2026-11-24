use lorengine::{
    chunking::chunk_file,
    config::Config,
    indexer,
    types::{CorpusKind, SourceStanding},
};
use std::{fs, path::Path};

fn sample() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../T01/fixtures/acceptance")
}
#[test]
fn exact_sample_record_locators_and_bytes() {
    let root = sample();
    let path = root.join("notes/08_35_transcript.json");
    let before = fs::read(&path).unwrap();
    let (file, chunks) = chunk_file(&path, &root, CorpusKind::Conversation).unwrap();
    assert_eq!(chunks.len(), 13);
    assert_eq!(
        file.content_hash,
        blake3::hash(&before).to_hex().to_string()
    );
    let r = chunks[6].source_reference.as_ref().unwrap();
    assert_eq!(r.locator.segment_id, Some(12));
    assert_eq!(r.locator.start_ms, Some(180000));
    assert_eq!(r.locator.end_ms, Some(210000));
    assert_eq!(r.standing, SourceStanding::Derived);
    assert_eq!(r.original_blake3, None);
    assert_eq!(r.locator.session_id, None);
    assert_eq!(r.annotations["admitted_json_pointer"], "/segments/6");
    let value: serde_json::Value = serde_json::from_slice(&before).unwrap();
    assert_eq!(
        chunks[6].content,
        value.pointer("/segments/6/text").unwrap().as_str().unwrap()
    );
    assert_eq!(before, fs::read(path).unwrap());
    let path = root.join("notes/current_operator_turns.json");
    let (_, chunks) = chunk_file(&path, &root, CorpusKind::Conversation).unwrap();
    assert_eq!(chunks.len(), 3);
    let r = chunks[2].source_reference.as_ref().unwrap();
    assert_eq!(r.locator.line_start, Some(321));
    assert!(r
        .original_path
        .as_ref()
        .unwrap()
        .ends_with("ac6f2261-1f31-5dca-b8e3-5715a7b8f243.jsonl"));
    assert_eq!(r.locator.turn_id, None);
    assert_eq!(r.original_blake3, None);
}
#[test]
fn changes_renames_duplicates_and_additions_preserve_occurrences() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.json");
    let record = serde_json::json!({"source":"/owner/session.jsonl","line":7,"text":"QROC chosen"});
    fs::write(
        &a,
        serde_json::to_vec(&vec![record.clone(), record.clone()]).unwrap(),
    )
    .unwrap();
    let (old_file, old) = chunk_file(&a, dir.path(), CorpusKind::Conversation).unwrap();
    assert_eq!(old.len(), 1);
    assert_eq!(
        old[0].source_reference.as_ref().unwrap().annotations["admitted_duplicate_json_pointers"],
        "/0,/1"
    );
    let b = dir.path().join("renamed.json");
    fs::rename(&a, &b).unwrap();
    let (_, renamed) = chunk_file(&b, dir.path(), CorpusKind::Conversation).unwrap();
    assert_eq!(
        old[0].source_reference.as_ref().unwrap().source_id,
        renamed[0].source_reference.as_ref().unwrap().source_id
    );
    let mut revised = record.clone();
    revised["text"] = "QROC revised".into();
    fs::write(
        &b,
        serde_json::to_vec(&vec![
            record,
            revised,
            serde_json::json!({"source":"/owner/session.jsonl","line":8,"text":"added"}),
        ])
        .unwrap(),
    )
    .unwrap();
    let (new_file, new) = chunk_file(&b, dir.path(), CorpusKind::Conversation).unwrap();
    assert_eq!(new.len(), 3);
    assert_ne!(old_file.content_hash, new_file.content_hash);
    assert_eq!(old[0].content, "QROC chosen");
    assert!(old[0]
        .source_reference
        .as_ref()
        .unwrap()
        .annotations
        .contains_key("name_candidate:QROC"));
}
#[test]
fn malformed_missing_and_unsupported_are_visible() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("bad.json");
    for text in [
        "{",
        "[]",
        r#"[{"text":"no locator"}]"#,
        r#"{"segments":[{"chunk_id":0,"text":"x","start_ms":2,"end_ms":1}]}"#,
        r#"{"segments":[{"chunk_id":0,"text":"x","start_ms":0,"end_ms":1}],"total_chunks":4}"#,
    ] {
        fs::write(&p, text).unwrap();
        assert!(chunk_file(&p, dir.path(), CorpusKind::Conversation).is_err());
    }
    let mut config = Config::default();
    config.corpus.chat_paths = vec![".".into()];
    assert!(indexer::prepare(dir.path(), &config, &[p.clone()]).is_err());
    let missing = indexer::prepare(dir.path(), &config, &[dir.path().join("absent")]).unwrap();
    assert_eq!(missing.skipped, 1);
    assert!(missing.files.is_empty());
    let native = dir.path().join("native.jsonl");
    fs::write(&native, "{}\n").unwrap();
    assert!(indexer::prepare(dir.path(), &config, &[native])
        .unwrap_err()
        .to_string()
        .contains("native"));
    config.indexing.ignore = vec!["bad.json".into()];
    let corpus = indexer::prepare(dir.path(), &config, &[p]).unwrap();
    assert_eq!(corpus.skipped, 1);
    assert!(corpus.chunks.is_empty());
}
#[test]
fn bounded_records_code_and_document_lineage() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("long.json");
    fs::write(
        &p,
        serde_json::to_vec(&serde_json::json!([{"source":"x","line":1,"text":"é".repeat(14000)}]))
            .unwrap(),
    )
    .unwrap();
    let (_, chunks) = chunk_file(&p, dir.path(), CorpusKind::Conversation).unwrap();
    assert!(chunks.len() > 1);
    assert!(chunks.iter().all(|c| c.content.chars().count() <= 6000));
    for name in ["x.rs", "x.md"] {
        let p = dir.path().join(name);
        fs::write(&p, "a".repeat(9000)).unwrap();
        let (_, chunks) = chunk_file(&p, dir.path(), CorpusKind::Project).unwrap();
        assert!(chunks.iter().all(|c| c.content.chars().count() <= 4000));
        assert!(chunks.iter().all(|c| c.source_reference.is_some()));
    }
}
#[test]
fn immutable_generations_and_retrieved_exports_resolve() {
    use lorengine::{engine::Engine, types::QueryOptions};
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("notes")).unwrap();
    for name in ["current_operator_turns.json", "08_35_transcript.json"] {
        fs::copy(
            sample().join("notes").join(name),
            dir.path().join("notes").join(name),
        )
        .unwrap();
    }
    let mut config = Config::default();
    config.corpus.roots = vec!["notes".into()];
    config.corpus.chat_paths = vec!["notes".into()];
    let engine = Engine::open(dir.path(), config).unwrap();
    let first = engine.sync().unwrap();
    let pack = engine
        .query(
            "Use Sol Medium throughout",
            QueryOptions {
                limit: 20,
                token_budget: Some(12000),
                ..Default::default()
            },
        )
        .unwrap();
    let refs = pack
        .primary_anchors
        .iter()
        .chain(pack.authority_anchors.iter())
        .filter_map(|a| a.source_reference.as_ref())
        .chain(
            pack.supporting_evidence
                .iter()
                .filter_map(|a| a.source_reference.as_ref()),
        )
        .collect::<Vec<_>>();
    assert!(refs.iter().any(|r| r.locator.line_start == Some(321)));
    assert!(refs.iter().any(|r| r.locator.segment_id.is_some()));
    for r in refs {
        let bytes = fs::read(dir.path().join(&r.admitted_path)).unwrap();
        assert_eq!(r.admitted_blake3, blake3::hash(&bytes).to_hex().to_string());
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(json
            .pointer(&r.annotations["admitted_json_pointer"])
            .is_some());
    }
    let p = dir.path().join("notes/current_operator_turns.json");
    let original = fs::read(&p).unwrap();
    let mut revised: serde_json::Value = serde_json::from_slice(&original).unwrap();
    revised[2]["text"] = "Revised explicit model direction".into();
    fs::write(&p, serde_json::to_vec(&revised).unwrap()).unwrap();
    let second = engine.sync().unwrap();
    assert_ne!(first.generation_id, second.generation_id);
    let store = lorengine::store::Store::new(dir.path());
    let old = store.load(&first.generation_id).unwrap();
    assert!(old
        .chunks
        .iter()
        .any(|c| c.content.contains("Use Sol Medium throughout")));
    assert!(old.chunks.iter().any(|c| c
        .source_reference
        .as_ref()
        .is_some_and(|r| r.admitted_blake3 == blake3::hash(&original).to_hex().to_string())));
}

#[test]
fn admitted_native_sample_retains_session_message_turn_and_offsets() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/native");
    let path = root.join("native.jsonl");
    let raw = fs::read(&path).unwrap();
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("manifest.json")).unwrap()).unwrap();
    let (_, chunks) = chunk_file(&path, &root, CorpusKind::Conversation).unwrap();
    assert!(chunks.len() > 5); // long native messages remain bounded pieces
    assert!(chunks.iter().all(|c| c.content.chars().count() <= 6000));
    for c in &chunks {
        let r = c.source_reference.as_ref().unwrap();
        assert_eq!(
            r.locator.session_id.as_deref(),
            manifest["native_session_id"].as_str()
        );
        assert_eq!(r.admitted_blake3, blake3::hash(&raw).to_hex().to_string());
        let line = r.locator.line_start.unwrap();
        assert_eq!(c.line_start, line);
        if line < 8 {
            assert_eq!(r.locator.turn_id, None);
        }
        let pinned = &manifest["records"][line as usize - 1];
        assert_eq!(
            r.annotations["native_message_id"],
            pinned["id"].as_str().unwrap()
        );
        assert_eq!(
            r.annotations["admitted_byte_range_half_open"],
            format!(
                "{}..{}",
                pinned["byte_range_half_open"][0], pinned["byte_range_half_open"][1]
            )
        );
        assert_eq!(r.original_blake3, None); // supplement provides SHA256, not full-original BLAKE3
        assert_eq!(
            r.original_path.as_deref(),
            manifest["original_path"].as_str()
        );
    }
    let last = chunks
        .iter()
        .find(|c| c.line_start == 9)
        .unwrap()
        .source_reference
        .as_ref()
        .unwrap();
    assert_eq!(
        last.locator.turn_id.as_deref(),
        manifest["native_turn_ids"][0].as_str()
    );
    assert_eq!(
        last.annotations["omitted_non_message_records"],
        "1:session_meta,2:event_msg,7:world_state,8:turn_context"
    );
    assert_eq!(raw, fs::read(&path).unwrap());
    let dir = tempfile::tempdir().unwrap();
    fs::copy(&path, dir.path().join("native.jsonl")).unwrap();
    fs::copy(root.join("manifest.json"), dir.path().join("manifest.json")).unwrap();
    let mut config = Config::default();
    config.corpus.chat_paths = vec![".".into()];
    config.indexing.ignore = vec!["manifest.json".into()];
    let engine = lorengine::engine::Engine::open(dir.path(), config).unwrap();
    engine.sync().unwrap();
    let pack = engine
        .query(
            "directives completion qream rebuild",
            lorengine::types::QueryOptions {
                limit: 20,
                token_budget: Some(12000),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(pack
        .primary_anchors
        .iter()
        .chain(pack.authority_anchors.iter())
        .filter_map(|a| a.source_reference.as_ref())
        .chain(
            pack.supporting_evidence
                .iter()
                .filter_map(|a| a.source_reference.as_ref())
        )
        .any(|r| r.locator.line_start == Some(9)
            && r.locator.turn_id == last.locator.turn_id
            && r.original_path == last.original_path));
}

#[test]
fn native_rename_revision_and_bad_custody_are_explicit() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/native");
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("native.jsonl");
    fs::copy(fixture.join("native.jsonl"), &original).unwrap();
    let (_, first) = chunk_file(&original, dir.path(), CorpusKind::Conversation).unwrap();
    let moved = dir.path().join("moved.jsonl");
    fs::rename(&original, &moved).unwrap();
    let (_, next) = chunk_file(&moved, dir.path(), CorpusKind::Conversation).unwrap();
    assert_eq!(
        first
            .last()
            .unwrap()
            .source_reference
            .as_ref()
            .unwrap()
            .source_id,
        next.last()
            .unwrap()
            .source_reference
            .as_ref()
            .unwrap()
            .source_id
    );
    let mut lines = fs::read_to_string(&moved)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut last: serde_json::Value = serde_json::from_str(lines.last().unwrap()).unwrap();
    last["payload"]["content"][0]["text"] = "revision".into();
    *lines.last_mut().unwrap() = serde_json::to_string(&last).unwrap();
    fs::write(&moved, lines.join("\n") + "\n").unwrap();
    let (_, revised) = chunk_file(&moved, dir.path(), CorpusKind::Conversation).unwrap();
    assert_eq!(
        next.last()
            .unwrap()
            .source_reference
            .as_ref()
            .unwrap()
            .source_id,
        revised
            .last()
            .unwrap()
            .source_reference
            .as_ref()
            .unwrap()
            .source_id
    );
    assert_ne!(
        next.last()
            .unwrap()
            .source_reference
            .as_ref()
            .unwrap()
            .admitted_blake3,
        revised
            .last()
            .unwrap()
            .source_reference
            .as_ref()
            .unwrap()
            .admitted_blake3
    );
    fs::copy(fixture.join("native.jsonl"), &original).unwrap();
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.join("manifest.json")).unwrap()).unwrap();
    manifest["records"][8]["id"] = "wrong".into();
    fs::write(
        dir.path().join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    assert!(chunk_file(&original, dir.path(), CorpusKind::Conversation)
        .unwrap_err()
        .to_string()
        .contains("custody"));
    let collision = dir.path().join("collision.json");
    fs::write(
        &collision,
        r#"[{"source":"a","line":1,"text":"same"},{"source":"b","line":2,"text":"same"}]"#,
    )
    .unwrap();
    assert!(chunk_file(&collision, dir.path(), CorpusKind::Conversation)
        .unwrap_err()
        .to_string()
        .contains("collide"));
}
