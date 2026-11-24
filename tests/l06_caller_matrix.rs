//! The shared caller core over the his-words readers, end to end on planted entries only:
//! a finite checkpoint reads every named source, then each caller reads the built stores.
//! Worker and unknown callers get nothing of his or held about him; his own side gets typed and spoken.
use lorengine::{
    config::Config,
    engine::Engine,
    light_store::LightStore,
    source_readers::{read_sources_for, Caller, CallerIdentity, Kind, SourceRoot},
};
use serde_json::json;
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

fn put(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// One planted sentinel per source kind; each is a word no other fixture contains.
const SENTINELS: [(&str, &str); 7] = [
    ("claude", "zephyrclaude"),
    ("codex", "zephyrcodex"),
    ("chatgpt", "zephyrchatgpt"),
    ("opencode", "zephyropencode"),
    ("voxtype", "zephyrvoxtype"),
    ("corrected", "zephyrcorrected"),
    ("ledger", "zephyrledger"),
];

fn plant(root: &Path) {
    use sha2::{Digest, Sha256};
    let human = json!({"origin":{"kind":"human"},"promptSource":"typed","turnOrigin":"human"});
    let mut typed = json!({"type":"user","sessionId":"planted-own","cwd":root,"uuid":"u1",
        "timestamp":"2026-10-03T12:00:00Z","message":{"role":"user","content":"planted zephyrclaude intent"}});
    typed
        .as_object_mut()
        .unwrap()
        .extend(human.as_object().unwrap().clone());
    let reply = json!({"type":"assistant","sessionId":"planted-own","uuid":"a1",
        "message":{"role":"assistant","content":[{"type":"text","text":"planted zephyrassistant reply"}]}});
    put(root, "claude/p/own.jsonl", &format!("{typed}\n{reply}\n"));
    put(root, "codex/rollout.jsonl", &[
        json!({"type":"session_meta","payload":{"id":"planted-codex","cwd":root,"source":"cli","thread_source":"user"}}),
        json!({"type":"response_item","timestamp":"2026-10-04T12:00:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"planted zephyrcodex intent"}]}}),
    ].iter().map(|r| format!("{r}\n")).collect::<String>());
    put(root, "chatgpt/raw/c.json", &json!({"conversation_id":"planted-chatgpt","mapping":{
        "u":{"message":{"id":"u","author":{"role":"user"},"create_time":1_790_000_000.0,"content":{"parts":["planted zephyrchatgpt intent"]}}}}}).to_string());
    let meeting = "voxtype/2026-10-05-2026-10-05-09_00";
    put(root, &format!("{meeting}/transcript.json"), &json!({"segments":[
        {"source":"microphone","speaker_id":"You","chunk_id":0,"start_ms":0,"text":"planted zephyrvoxtype intent"}]}).to_string());
    put(
        root,
        &format!("{meeting}/metadata.json"),
        &json!({"started_at":"2026-10-05T13:00:00Z"}).to_string(),
    );
    let run = "runs/voice/2026-10-06-2026-10-06-10_00";
    put(root, &format!("{run}/transcript.json"), &json!({"segments":[
        {"source":"microphone","speaker_id":"You","chunk_id":0,"start_ms":0,"text":"planted original"}]}).to_string());
    let corrected = "[0] planted zephyrcorrected intent\n";
    put(root, &format!("{run}/corrected_transcript.md"), corrected);
    put(
        root,
        &format!("{run}/corrections.json"),
        &json!({"source":{"kind":"voxtype",
        "path":root.join(format!("{run}/transcript.json")),"ref":"voxtype:planted","units":1,
        "metadata":{"started_at":"2026-10-06T14:00:00Z"}},
        "outputs":{"corrected_transcript.md":format!("{:x}",Sha256::digest(corrected))}})
        .to_string(),
    );
    put(
        root,
        &format!("{run}/ledger.json"),
        &json!([{"id":"VN-1","capture":"planted zephyrledger capture","sources":["L1"]}])
            .to_string(),
    );
    let db = root.join("opencode/opencode.db");
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(&db).unwrap();
    db.execute_batch("CREATE TABLE session(id TEXT); CREATE TABLE message(id TEXT,session_id TEXT,data TEXT); CREATE TABLE part(id TEXT,message_id TEXT,session_id TEXT,data TEXT); INSERT INTO session VALUES('planted-opencode');").unwrap();
    db.execute(
        "INSERT INTO message VALUES('m','planted-opencode',?1)",
        [json!({"role":"user","time":{"created":1_790_000_000_000_u64}}).to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO part VALUES('p','m','planted-opencode',?1)",
        [json!({"type":"text","text":"planted zephyropencode intent"}).to_string()],
    )
    .unwrap();
}

fn policy(root: &Path) {
    let mut policy = include_str!("../policy/policy-v3.toml")
        .split("[[private_source]]")
        .next()
        .unwrap()
        .to_string();
    for (kind, place) in [
        ("claude", "home:claude/**/*.jsonl"),
        ("codex", "home:codex/**/*.jsonl"),
        ("chatgpt", "home:chatgpt/**"),
        ("opencode", "home:opencode/**"),
        ("voxtype", "home:voxtype/**/transcript.json"),
        ("corrected_voice", "home:runs/voice/**"),
        ("voice_ledger", "home:runs/voice/**"),
    ] {
        policy.push_str(&format!(
            "\n[[private_source]]\nkind='{kind}'\nplace='{place}'\n"
        ));
    }
    put(root, "policy.toml", &policy);
}

#[test]
fn every_named_source_reaches_only_his_side() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    put(
        root,
        "ovrin.build.json",
        r#"{"schema":"ovrin.namespace_build/v3","roots":[{"role":"constitution","dir":"canon"}],"projects":{}}"#,
    );
    put(root, "canon/rule.md", "Preserve the original source.\n");
    plant(root);
    policy(root);
    let mut config = Config::default();
    config.indexing.policy_v2 = true;
    config.indexing.namespace_manifest = Some(root.join("ovrin.build.json"));
    config.indexing.policy_file = Some(root.join("policy.toml"));
    config.corpus.roots = vec!["canon".into()];
    let engine = Engine::open(root, config).unwrap();
    engine.update(&[]).unwrap();
    let (private, agent) = engine.words_store_paths();
    let deadline = || Instant::now() + Duration::from_secs(5);

    // Every source is present on his side, each passage carrying author, layer and period.
    let all = LightStore::open_read_only(&private, deadline())
        .unwrap()
        .for_caller(CallerIdentity::Own);
    for (kind, word) in SENTINELS {
        let ids = all.search(word, 4).unwrap();
        assert_eq!(ids.len(), 1, "{kind} on his side");
        let chunk = all.chunk(&ids[0]).unwrap().unwrap();
        let m = &chunk.metadata;
        let author = if kind == "ledger" {
            "editor"
        } else {
            "operator"
        };
        assert_eq!(m["author"], author, "{kind}");
        assert_eq!(m["side"], "private", "{kind}");
        assert!(
            m["period"].starts_with("2026-") || m["period"].starts_with("2025-"),
            "{kind}: {m:?}"
        );
        assert_ne!(m["period_basis"], "none", "{kind}");
    }
    assert!(all.search("zephyrassistant", 4).unwrap().is_empty());

    // The matrix: every store, every closed caller; then his own side gets typed and spoken.
    for identity in [CallerIdentity::Worker, CallerIdentity::Unknown] {
        for path in [&private, &agent] {
            let view = LightStore::open_read_only(path, deadline())
                .unwrap()
                .for_caller(identity);
            for (kind, word) in SENTINELS {
                assert!(
                    view.search(word, 4).unwrap().is_empty(),
                    "{identity:?} reached {kind} in {}",
                    path.display()
                );
            }
            // Even a chunk id learned elsewhere opens nothing.
            for (_, word) in SENTINELS {
                for id in all.search(word, 4).unwrap() {
                    assert!(
                        view.chunk(&id).unwrap().is_none(),
                        "{identity:?} opened {word}"
                    );
                }
            }
        }
    }
    let own_typed = all.search("zephyrcodex", 4).unwrap();
    let own_spoken = all.search("zephyrcorrected", 4).unwrap();
    assert!(!own_typed.is_empty() && !own_spoken.is_empty());
    for word in [
        "zephyrclaude",
        "zephyrcodex",
        "zephyrchatgpt",
        "zephyropencode",
    ] {
        let id = &all.search(word, 4).unwrap()[0];
        assert_eq!(
            all.chunk(id).unwrap().unwrap().metadata["layer"],
            "typed",
            "{word}"
        );
    }
    for word in ["zephyrvoxtype", "zephyrcorrected"] {
        let id = &all.search(word, 4).unwrap()[0];
        assert_eq!(
            all.chunk(id).unwrap().unwrap().metadata["layer"],
            "spoken",
            "{word}"
        );
    }
    // An unattributed engine query reaches nothing of his either.
    if let Ok(pack) = engine.query_unattributed(
        "zephyrclaude zephyrledger zephyrvoxtype",
        Default::default(),
    ) {
        let text = serde_json::to_string(&pack).unwrap();
        for (kind, word) in SENTINELS {
            assert!(!text.contains(word), "unattributed query reached {kind}");
        }
    }
    println!(
        "his side: 7/7 sources with author, layer, period; worker and unknown: 0/7 in both stores"
    );
}

#[test]
fn reader_side_rule_holds_for_each_caller_shape() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    plant(root);
    let runs = root.join("06_memory/runs");
    let roots: Vec<_> = [
        (Kind::Claude, "claude"),
        (Kind::Codex, "codex"),
        (Kind::Chatgpt, "chatgpt"),
        (Kind::Opencode, "opencode/opencode.db"),
        (Kind::Voxtype, "voxtype"),
        (Kind::CorrectedVoice, "runs/voice"),
        (Kind::VoiceLedger, "runs/voice"),
    ]
    .into_iter()
    .map(|(kind, path)| SourceRoot {
        kind,
        path: root.join(path),
    })
    .collect();
    for (name, folder, verified, marker, spoken) in [
        ("worker", runs.join("task"), true, false, false),
        ("unknown", root.to_path_buf(), false, false, false),
        ("named-note-worker", root.to_path_buf(), true, true, false),
        ("own", root.to_path_buf(), true, false, true),
    ] {
        let mut caller = Caller::from_markers(folder, vec![runs.clone()], []);
        caller.agent_marker = marker;
        caller.session_verified = verified;
        let mut texts = Vec::new();
        read_sources_for(&roots, &caller, |c| texts.push(c.text));
        let got = |word: &str| texts.iter().any(|t| t.contains(word));
        // Only his own side receives anything of his; a closed caller gets nothing at all.
        for (kind, word) in SENTINELS {
            assert_eq!(got(word), spoken, "{name}: {kind}");
        }
    }
}
