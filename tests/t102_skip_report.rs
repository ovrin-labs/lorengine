use lorengine::{
    config::{Config, EmbeddingBackendKind},
    engine::Engine,
    types::OmissionCode,
};
use std::{collections::BTreeMap, fs, path::Path};

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

#[test]
fn refused_transcripts_produce_typed_receipts_without_aborting() {
    let temp = tempfile::tempdir().unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/t102");
    copy_tree(&fixtures.join("voice"), &temp.path().join("voice"));
    let mut config = Config::default();
    config.embedding.backend = EmbeddingBackendKind::Hashing;
    config.corpus.roots = vec![];
    config.corpus.chat_paths = vec!["voice".into()];
    let engine = Engine::open(temp.path(), config.clone()).unwrap();
    let prepared =
        lorengine::indexer::prepare(temp.path(), &config, &[temp.path().join("voice")]).unwrap();
    assert_eq!(prepared.files.len(), 29);
    assert_eq!(prepared.omissions.len(), 7);
    let manifest = engine.sync().unwrap();
    assert_eq!(manifest.file_count, 29);
    assert_eq!(manifest.omissions, prepared.omissions);
    let mut counts = BTreeMap::new();
    for item in &manifest.omissions {
        let code = serde_json::to_value(item.code)
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned();
        *counts.entry(code).or_insert(0) += 1;
    }
    assert_eq!(counts["empty"], 4);
    assert_eq!(counts["no_microphone_segments"], 2);
    assert_eq!(counts["locator_collision"], 1);
    let expected: serde_json::Value =
        serde_json::from_slice(&fs::read(fixtures.join("EXCLUDED.json")).unwrap()).unwrap();
    let mut wanted = BTreeMap::new();
    for (key, code) in [
        ("excluded_empty_transcripts", OmissionCode::Empty),
        (
            "excluded_no_microphone_segments",
            OmissionCode::NoMicrophoneSegments,
        ),
    ] {
        for path in expected[key].as_array().unwrap() {
            wanted.insert(path.as_str().unwrap().to_owned(), code);
        }
    }
    for item in expected["excluded_by_product_refusal"].as_array().unwrap() {
        wanted.insert(
            item["file"].as_str().unwrap().to_owned(),
            OmissionCode::LocatorCollision,
        );
    }
    let actual = manifest
        .omissions
        .iter()
        .map(|o| (o.path.clone(), o.code))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(actual, wanted);
    assert!(manifest.omissions.iter().all(|o| !o.detail.is_empty()));
    println!("files=29 omissions=7 empty=4 no_microphone_segments=2 locator_collision=1");
    println!("diff: none");
    let recent = engine.recent_job_receipt().unwrap().unwrap();
    let receipt = engine.job_receipt(&recent.job_id).unwrap();
    assert_eq!(receipt.omissions, manifest.omissions);
    let receipt_json = serde_json::to_value(&receipt).unwrap();
    assert_eq!(
        receipt_json["omissions"],
        serde_json::to_value(&manifest.omissions).unwrap()
    );
    assert_eq!(
        engine.generation_info().unwrap().unwrap().omissions,
        manifest.omissions
    );
}

#[test]
fn corrupt_sources_are_omitted_and_old_json_contracts_default() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("chat")).unwrap();
    fs::write(
        temp.path().join("chat/empty-name-nonutf8.json"),
        b"\xff\xfe",
    )
    .unwrap();
    fs::write(temp.path().join("chat/nul.json"), b"hello\0world").unwrap();
    fs::write(temp.path().join("chat/unsupported.json"), b"{bad JSON").unwrap();
    fs::write(
        temp.path().join("chat/native.jsonl"),
        b"{\"type\":\"session_meta\",\"payload\":{\"id\":\"t102\"}}\n",
    )
    .unwrap();
    let mut config = Config::default();
    config.embedding.backend = EmbeddingBackendKind::Hashing;
    config.corpus.roots = vec![];
    config.corpus.chat_paths = vec!["chat".into()];
    let engine = Engine::open(temp.path(), config.clone()).unwrap();
    let manifest = engine.sync().unwrap();
    let actual = manifest
        .omissions
        .iter()
        .map(|o| (o.path.as_str(), o.code))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        actual["chat/empty-name-nonutf8.json"],
        OmissionCode::NonUtf8
    );
    assert_eq!(actual["chat/nul.json"], OmissionCode::NulByte);
    assert_eq!(
        actual["chat/unsupported.json"],
        OmissionCode::UnsupportedContent
    );
    assert_eq!(
        actual["chat/native.jsonl"],
        OmissionCode::NoSearchableMessages
    );
    let mut legacy = serde_json::to_value(&manifest).unwrap();
    legacy.as_object_mut().unwrap().remove("omissions");
    legacy
        .as_object_mut()
        .unwrap()
        .remove("embedding_reuse_identity");
    let loaded: lorengine::store::GenerationManifest = serde_json::from_value(legacy).unwrap();
    assert!(loaded.omissions.is_empty());
    assert!(loaded.embedding_reuse_identity.is_none());
    let mut legacy = serde_json::to_value(engine.recent_job_receipt().unwrap().unwrap()).unwrap();
    for field in ["omissions", "embedded", "reused"] {
        legacy.as_object_mut().unwrap().remove(field);
    }
    let loaded: lorengine::types::JobReceipt = serde_json::from_value(legacy).unwrap();
    assert!(loaded.omissions.is_empty());
    assert_eq!((loaded.embedded, loaded.reused), (0, 0));
    let mut cap = config;
    cap.indexing.max_bytes_per_job = 1;
    assert!(matches!(
        lorengine::indexer::prepare(temp.path(), &cap, &[temp.path().join("chat")]),
        Err(lorengine::Error::Config(_))
    ));
    println!("corrupt sources: non_utf8 nul_byte no_searchable_messages unsupported_content; serde defaults; byte cap pass");
}
