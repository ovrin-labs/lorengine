use lorengine::{
    config::{Config, EmbeddingConfig},
    embedder::{build_static, measure_rate, EmbedRole, Embedder, StaticEmbedder},
    engine::Engine,
};
use serde_json::json;
use std::{fs, path::Path};

fn fixture(dir: &Path, half: bool) {
    fs::create_dir_all(dir).unwrap();
    let mut vocab = serde_json::Map::new();
    for (i, word) in [
        "[UNK]", "hello", "world", "##s", "!", "chat", "local", "context",
    ]
    .iter()
    .enumerate()
    {
        vocab.insert(word.to_string(), json!(i));
    }
    for i in 8..60 {
        vocab.insert(format!("token{i}"), json!(i));
    }
    fs::write(dir.join("tokenizer.json"), serde_json::to_vec(&json!({"model":{"type":"WordPiece","unk_token":"[UNK]","vocab":vocab},"normalizer":{"lowercase":true}})).unwrap()).unwrap();
    fs::write(
        dir.join("config.json"),
        r#"{"model_id":"fixture","normalize":true}"#,
    )
    .unwrap();
    let mut values = Vec::new();
    for row in 0..60 {
        for col in 0..16 {
            let v = if row % 16 == col { 1_f32 } else { 0.0 };
            if half {
                values.extend_from_slice(&(if v == 1.0 { 0x3c00_u16 } else { 0 }).to_le_bytes());
            } else {
                values.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    write_tensor(
        dir,
        json!({"embeddings":{"dtype":if half {"F16"} else {"F32"},"shape":[60,16],"data_offsets":[0,values.len()]}}),
        &values,
    );
}
fn write_tensor(dir: &Path, header: serde_json::Value, data: &[u8]) {
    let header = serde_json::to_vec(&header).unwrap();
    let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
    bytes.extend(header);
    bytes.extend(data);
    fs::write(dir.join("model.safetensors"), bytes).unwrap();
}
fn error(dir: &Path) -> String {
    StaticEmbedder::open(dir, None)
        .err()
        .expect("must refuse")
        .to_string()
}
fn close(a: &[f32], b: &[f32]) {
    assert_eq!(a.len(), b.len());
    for (a, b) in a.iter().zip(b) {
        assert!((a - b).abs() < 1e-6, "{a} != {b}");
    }
}
#[test]
fn exact_vectors_f32_and_f16_three_texts_roles_and_empty() {
    for half in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path(), half);
        let model = StaticEmbedder::open(temp.path(), None).unwrap();
        let texts = vec!["HELLO world".into(), "worlds!".into(), "hello".into()];
        let out = model.embed_batch(&texts).unwrap();
        let mut a = vec![0.0; 16];
        a[1] = 1.0 / 2_f32.sqrt();
        a[2] = a[1];
        let mut b = vec![0.0; 16];
        for i in [2, 3, 4] {
            b[i] = 1.0 / 3_f32.sqrt();
        }
        let mut c = vec![0.0; 16];
        c[1] = 1.0;
        for (v, expected) in out.iter().zip([a, b, c]) {
            close(v, &expected);
        }
        assert_eq!(
            out,
            model.embed_batch_role(&texts, EmbedRole::Query).unwrap()
        );
        assert_eq!(model.embed_batch(&["".into()]).unwrap()[0], vec![0.0; 16]);
        println!(
            "exact vectors: dtype={} 3/3 texts + empty + symmetric roles",
            if half { "F16" } else { "F32" }
        );
    }
}
#[test]
fn unknown_and_failed_wordpiece_are_one_unknown() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path(), false);
    let model = StaticEmbedder::open(t.path(), None).unwrap();
    for text in ["missing", "hellobogus", &"x".repeat(101)] {
        let v = model.embed_batch(&[text.into()]).unwrap();
        assert_eq!(v[0][0], 1.0);
        assert_eq!(v[0].iter().sum::<f32>(), 1.0);
    }
}
#[test]
fn pin_refuses_tampering_and_selection_requires_folder() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path(), false);
    let path = t.path().join("model.safetensors");
    let mut bytes = fs::read(&path).unwrap();
    let hash = blake3::hash(&bytes).to_hex().to_string();
    let cfg = EmbeddingConfig {
        model_path: Some(t.path().into()),
        model_blake3: Some(hash.clone()),
        ..Default::default()
    };
    assert!(build_static(&cfg).is_ok());
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(path, bytes).unwrap();
    let message = StaticEmbedder::open(t.path(), Some(&hash))
        .err()
        .unwrap()
        .to_string();
    assert!(message.contains("blake3 mismatch"));
    println!("tampered fixture refused: {message}");
    assert!(build_static(&EmbeddingConfig::default()).is_err());
}
#[test]
fn refuses_oversized_header() {
    let t = tempfile::tempdir().unwrap();
    fs::write(
        t.path().join("model.safetensors"),
        100_000_001_u64.to_le_bytes(),
    )
    .unwrap();
    assert!(error(t.path()).contains("header exceeds"));
}
#[test]
fn refuses_shape_byte_mismatch() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path(), false);
    write_tensor(
        t.path(),
        json!({"embeddings":{"dtype":"F32","shape":[60,16],"data_offsets":[0,4]}}),
        &[0; 4],
    );
    assert!(error(t.path()).contains("byte length"));
}
#[test]
fn refuses_vocabulary_size_mismatch() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path(), false);
    write_tensor(
        t.path(),
        json!({"embeddings":{"dtype":"F32","shape":[1,16],"data_offsets":[0,64]}}),
        &[0; 64],
    );
    assert!(error(t.path()).contains("vocabulary size"));
}
#[test]
fn refuses_other_dtype() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path(), false);
    write_tensor(
        t.path(),
        json!({"embeddings":{"dtype":"I32","shape":[60,16],"data_offsets":[0,3840]}}),
        &[0; 3840],
    );
    assert!(error(t.path()).contains("dtype"));
}
#[test]
fn refuses_nonfinite_f32_and_f16() {
    for half in [false, true] {
        let t = tempfile::tempdir().unwrap();
        fixture(t.path(), half);
        let p = t.path().join("model.safetensors");
        let mut bytes = fs::read(&p).unwrap();
        let n = bytes.len();
        if half {
            bytes[n - 2..].copy_from_slice(&0x7c00_u16.to_le_bytes());
        } else {
            bytes[n - 4..].copy_from_slice(&f32::NAN.to_le_bytes());
        }
        fs::write(p, bytes).unwrap();
        assert!(error(t.path()).contains("non-finite"));
    }
}
#[test]
fn unnormalized_mean_and_zero_are_finite() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path(), false);
    fs::write(t.path().join("config.json"), r#"{"normalize":false}"#).unwrap();
    let model = StaticEmbedder::open(t.path(), None).unwrap();
    let v = model.embed_batch(&["hello world".into()]).unwrap();
    assert_eq!(v[0][1], 0.5);
    assert_eq!(v[0][2], 0.5);
}
#[test]
fn rate_two_thousand_and_chat_sync() {
    let t = tempfile::tempdir().unwrap();
    let m = t.path().join("model");
    fixture(&m, false);
    let model = StaticEmbedder::open(&m, None).unwrap();
    let sample = vec!["hello world local chat context".to_owned(); 2000];
    let rate = measure_rate(&model, &sample).unwrap();
    assert_eq!(rate.sample_size, 2000);
    assert_eq!(rate.thread_count, 1);
    println!("fixture rate: {rate:?}");
    fs::create_dir(t.path().join("docs")).unwrap();
    fs::write(
        t.path().join("docs/chat.md"),
        "# Chat\nUser: hello world\nAssistant: local context\n",
    )
    .unwrap();
    let mut config = Config::default();
    config.corpus.roots = vec!["docs".into()];
    config.embedding.dimensions = 32;
    let engine = Engine::open_with_embedder(t.path(), config, Box::new(model)).unwrap();
    let generation = engine.sync().unwrap();
    assert!(generation.chunk_count > 0);
    assert!(generation.model_identity.starts_with("static:"));
    engine.sync().unwrap();
    let receipt = engine.recent_job_receipt().unwrap().unwrap();
    assert_eq!(receipt.embedded, 0);
    assert_eq!(receipt.reused, generation.chunk_count);
    println!(
        "chat sync: model={} chunks={} unchanged embedded={} reused={}",
        generation.model_identity, generation.chunk_count, receipt.embedded, receipt.reused
    );
    println!(
        "{}",
        fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .find(|s| s.starts_with("VmHWM:"))
            .unwrap()
    );
}

/// Explicit campaign proof only: no model or live filesystem is required by normal tests.
#[test]
#[ignore]
fn real_model_kernel_proof() {
    let dir = std::env::var("T11_MODEL_DIR").unwrap();
    let hash = std::env::var("T11_MODEL_HASH").unwrap();
    let sample_path = std::env::var("T11_SAMPLE").unwrap();
    let model = StaticEmbedder::open(&dir, Some(&hash)).unwrap();
    println!(
        "real pinned open: {} dimension={}",
        model.identity(),
        model.dimensions()
    );
    let out = model
        .embed_batch(&[
            "Local context indexing".into(),
            "Rust on the processor".into(),
            "Memory across sessions".into(),
        ])
        .unwrap();
    assert_eq!(out.len(), 3);
    for v in &out {
        assert_eq!(v.len(), 256);
        assert!((v.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-5);
    }
    println!("real smoke: 3/3 finite normalized 256-dimensional vectors");
    let scratch = std::env::var("T11_SCRATCH").unwrap();
    let bad = Path::new(&scratch).join("tampered");
    fs::create_dir_all(&bad).unwrap();
    for name in ["model.safetensors", "tokenizer.json", "config.json"] {
        fs::copy(Path::new(&dir).join(name), bad.join(name)).unwrap();
    }
    let p = bad.join("model.safetensors");
    let mut bytes = fs::read(&p).unwrap();
    let n = bytes.len();
    bytes[n - 1] ^= 1;
    fs::write(p, bytes).unwrap();
    let refusal = StaticEmbedder::open(&bad, Some(&hash))
        .err()
        .unwrap()
        .to_string();
    assert!(refusal.contains("blake3 mismatch"));
    println!("real tampered copy refused: {refusal}");
    let sample: Vec<String> = serde_json::from_slice(&fs::read(sample_path).unwrap()).unwrap();
    assert_eq!(sample.len(), 2000);
    let rate = measure_rate(&model, &sample).unwrap();
    println!("real kernel rate: {rate:?}");
    println!(
        "rate process pid={} {}",
        std::process::id(),
        fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .find(|s| s.starts_with("Cpus_allowed_list:"))
            .unwrap()
    );
    let root = Path::new(&scratch).join("real-index");
    fs::create_dir_all(root.join("docs")).unwrap();
    for (i, text) in sample.iter().take(3).enumerate() {
        fs::write(root.join(format!("docs/kernel{i}.md")), text).unwrap();
    }
    let mut config = Config::default();
    config.corpus.roots = vec!["docs".into()];
    config.embedding.dimensions = 256;
    let engine = Engine::open_with_embedder(&root, config, Box::new(model)).unwrap();
    let generation = engine.sync().unwrap();
    assert!(generation.chunk_count >= 3);
    assert!(generation.model_identity.starts_with("static:"));
    println!(
        "real scratch index: {} chunks={} dimensions={}",
        generation.model_identity, generation.chunk_count, generation.embedding_dimensions
    );
    println!(
        "{}",
        fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .find(|s| s.starts_with("VmHWM:"))
            .unwrap()
    );
}

#[test]
fn prepared_query_reads_exact_token_rows_without_model_files() {
    for half in [false, true] {
        let t = tempfile::tempdir().unwrap();
        fixture(t.path(), half);
        let model = StaticEmbedder::open(t.path(), None).unwrap();
        let c = rusqlite::Connection::open_in_memory().unwrap();
        model.prepare_query(&c).unwrap();
        // No model file is needed after preparation. Keep originals by moving them.
        fs::rename(
            t.path().join("model.safetensors"),
            t.path().join("saved.safetensors"),
        )
        .unwrap();
        for text in [
            "HELLO worlds!",
            "hellobogus",
            "",
            "你好 world",
            "hello—world",
            &"x".repeat(101),
        ] {
            let prepared = StaticEmbedder::open_prepared(&c, text).unwrap();
            assert_eq!(prepared.identity(), model.identity());
            assert_eq!(
                prepared.embed_batch(&[text.into()]).unwrap(),
                model.embed_batch(&[text.into()]).unwrap()
            );
        }
    }
}
