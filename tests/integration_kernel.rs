//! A complete finite engine journey over planted data, never installed state.
use lorengine::{
    config::{Config, EmbeddingBackendKind},
    embedder::{self, Embedder},
    engine::Engine,
    light_store::LightStore,
    store::Store,
    types::ModelStatus,
    Result,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
fn put(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}
struct Count {
    inner: Box<dyn Embedder>,
    calls: Arc<AtomicUsize>,
}
impl Embedder for Count {
    fn identity(&self) -> String {
        self.inner.identity()
    }
    fn dimensions(&self) -> usize {
        self.inner.dimensions()
    }
    fn status(&self) -> ModelStatus {
        self.inner.status()
    }
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.calls.fetch_add(texts.len(), Ordering::SeqCst);
        self.inner.embed_batch(texts)
    }
}
fn tiny_model(root: &Path) {
    fs::create_dir_all(root).unwrap();
    let header = serde_json::to_vec(
        &json!({"embeddings":{"dtype":"F32","shape":[1,32],"data_offsets":[0,128]}}),
    )
    .unwrap();
    let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
    bytes.extend(header);
    for _ in 0..32 {
        bytes.extend(1_f32.to_le_bytes());
    }
    fs::write(root.join("model.safetensors"), bytes).unwrap();
    fs::write(
        root.join("tokenizer.json"),
        r#"{"model":{"type":"WordPiece","unk_token":"[UNK]","vocab":{"[UNK]":0}}}"#,
    )
    .unwrap();
    fs::write(
        root.join("config.json"),
        r#"{"model_id":"planted","normalize":true}"#,
    )
    .unwrap();
}
fn open(root: &Path, c: Config, calls: Arc<AtomicUsize>) -> Engine {
    let inner = embedder::build(&c.embedding).unwrap();
    Engine::open_with_embedder(root, c, Box::new(Count { inner, calls })).unwrap()
}
fn shape_manifest(manifest: &Value, old: bool) -> Value {
    let mut value = manifest.clone();
    if old {
        let pairs = manifest["retired_roots"]
            .as_object()
            .unwrap()
            .iter()
            .filter_map(|(a, b)| b.as_str().map(|b| (a, b)))
            .collect::<Vec<_>>();
        for root in value["roots"].as_array_mut().unwrap() {
            let dir = root["dir"].as_str().unwrap().to_string();
            if let Some((from, _)) = pairs.iter().find(|(_, to)| *to == dir) {
                root["dir"] = json!(from);
            }
        }
        for project in value["projects"].as_object_mut().unwrap().values_mut() {
            for field in ["root", "documentation"] {
                if let Some(path) = project[field].as_str() {
                    let path = path.to_string();
                    if let Some((from, to)) = pairs
                        .iter()
                        .find(|(_, to)| path == *to || path.starts_with(&format!("{to}/")))
                    {
                        project[field] = json!(format!("{from}{}", &path[to.len()..]));
                    }
                }
            }
        }
    }
    value
}
#[test]
fn namespace_static_checkpoint_and_private_views() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let manifest: Value = serde_json::from_str(include_str!("fixtures/namespace-v3.json")).unwrap();
    let old = shape_manifest(&manifest, true);
    put(root, "ovrin.build.json", &old.to_string());
    let groups = [
        ("constitution", "canon", 20),
        ("governance", "rules", 20),
        ("ovrin", "soliton/src", 60),
        ("citium", "qroc/src", 60),
        ("zavent", "lorengine/src", 80),
        ("memory", "runs", 60),
    ];
    let mut c = Config::default();
    c.indexing.policy_v2 = true;
    c.indexing.namespace_manifest = Some(root.join("ovrin.build.json"));
    c.indexing.policy_v2_namespace_root = Some(root.to_path_buf());
    for (role, sub, count) in groups {
        let dir = old["roots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["role"] == role)
            .unwrap()["dir"]
            .as_str()
            .unwrap();
        c.corpus.roots.push(dir.into());
        for i in 0..count {
            let path = if role == "memory" {
                format!("{dir}/{sub}/r{i}/OUTCOME.md")
            } else {
                format!(
                    "{dir}/{sub}/f{i}.{}",
                    if matches!(role, "ovrin" | "citium" | "zavent") {
                        "rs"
                    } else {
                        "md"
                    }
                )
            };
            put(
                root,
                &path,
                &format!("Selected kernel document number {i} for {role}.\n"),
            );
        }
    }
    c.corpus.roots.remove(0);
    // Only these explicit policy declarations feed the private readers.
    let mut policy = include_str!("../policy/policy-v3.toml")
        .split("[[private_source]]")
        .next()
        .unwrap()
        .to_string();
    policy.push_str("\n[[private_source]]\nkind=\"claude\"\nplace=\"home:.claude/projects/demo/session.jsonl\"\n[[private_source]]\nkind=\"voxtype\"\nplace=\"home:.local/share/voxtype/meetings/**/transcript.json\"\n[[private_source]]\nkind=\"voice_ledger\"\nplace=\"home:ledgers/**\"\n");
    put(root, "policy.toml", &policy);
    c.indexing.policy_file = Some(root.join("policy.toml"));
    put(root,".claude/projects/demo/session.jsonl", "{\"sessionId\":\"planted-session\",\"uuid\":\"one\",\"message\":{\"role\":\"user\",\"content\":\"typedquartz intention\"}}\n");
    put(root, ".claude/projects/demo/excluded.jsonl", "{\"sessionId\":\"excluded\",\"message\":{\"role\":\"user\",\"content\":\"must not enter either view\"}}\n");
    put(root,".local/share/voxtype/meetings/one/transcript.json",&json!({"segments":[{"source":"microphone","speaker_id":"You","chunk_id":0,"text":"spokenquartz private intention"}]}).to_string());
    put(root,"ledgers/one/ledger.json",&json!([{"id":"one","capture":"ledgerquartz captured intention","sources":["voxtype:planted:0@1"]}]).to_string());
    c.embedding.backend = EmbeddingBackendKind::Static;
    if let Some(model) = std::env::var_os("T23_MODEL_DIR") {
        c.embedding.model_path = Some(model.into());
        c.embedding.model_blake3 =
            Some("82efbdca782502a13cb343507af0c93329e7c55dcc2894ea6fc61c8780151c0c".into());
    } else {
        let model = root.join("models");
        tiny_model(&model);
        c.embedding.model_path = Some(model);
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let engine = open(root, c.clone(), calls.clone());
    let census = engine.census().unwrap();
    let plan = engine.plan_sync().unwrap();
    assert!(!plan.blocked);
    assert_eq!(plan.sample_chunks, 200);
    assert!(plan.estimated_milliseconds < 7_200_000);
    assert_eq!(plan.embed_chunks, census.by_action["embed"].chunks);
    println!(
        "plan files={} chunks={} sample={}/200 rate={} chunks/s threads={} estimate_ms={}",
        plan.files_indexable,
        plan.embed_chunks,
        plan.sample_chunks,
        plan.sample_chunks_per_second,
        plan.estimate_threads,
        plan.estimated_milliseconds
    );
    let build = engine.sync().unwrap();
    let generation = Store::with_backend(root, true)
        .load_current()
        .unwrap()
        .unwrap();
    let mut actual = BTreeMap::<String, (u64, u64)>::new();
    for file in &generation.files {
        let d = census.explain(&file.path).unwrap();
        let n = actual.entry(d.rule.clone()).or_default();
        n.0 += 1;
        n.1 += file.chunk_ids.len() as u64;
    }
    let mut checked = 0;
    for (rule, n) in &census.by_rule {
        if n.chunks == 0 {
            continue;
        }
        checked += 1;
        assert_eq!(actual[rule], (n.files, n.chunks));
        println!(
            "rule={rule} census={}/{} index={}/{}",
            n.files, n.chunks, actual[rule].0, actual[rule].1
        );
    }
    assert_eq!(generation.files.len(), 300);
    assert_eq!(actual.len(), checked);
    println!(
        "per-rule equality {checked}/{checked}; difference=0; build_cost={}",
        serde_json::to_string(&build.cost).unwrap()
    );
    let edit = c.corpus.roots[2].join("soliton/src/f0.rs");
    put(root, edit.to_str().unwrap(), "newquartz updated intent\n");
    let before = engine.generation_info().unwrap().unwrap().generation_id;
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(
        engine.generation_info().unwrap().unwrap().generation_id,
        before
    );
    calls.store(0, Ordering::SeqCst);
    let update = engine.update(&[]).unwrap().unwrap();
    assert_eq!(update.cost.files_embedded, 1);
    assert_eq!(update.cost.chunks_embedded, 1);
    assert!(Store::with_backend(root, true)
        .load_current()
        .unwrap()
        .unwrap()
        .chunks
        .iter()
        .any(|c| c.content.contains("newquartz")));
    println!(
        "one-file checkpoint changed=1/300 embedded={} cost={}",
        update.cost.chunks_embedded,
        serde_json::to_string(&update.cost).unwrap()
    );
    let (private, agent) = engine.words_store_paths();
    let deadline = Instant::now() + Duration::from_secs(10);
    let private = LightStore::open_read_only(&private, deadline).unwrap();
    let agent = LightStore::open_read_only(&agent, deadline).unwrap();
    let (_, _, private_chunks, _) = private.load_all().unwrap();
    let (_, _, agent_chunks, _) = agent.load_all().unwrap();
    assert_eq!(private_chunks.len(), 3);
    assert_eq!(agent_chunks.len(), 2);
    assert!(agent_chunks.iter().all(|c| c.metadata["layer"] != "spoken"));
    assert!(private_chunks
        .iter()
        .all(|c| c.metadata["reopen"].contains("planted")
            || c.metadata["reopen"].contains("session_id")));
    assert!(generation
        .chunks
        .iter()
        .all(|c| !c.content.contains("quartz")));
    println!("private=3/3 agent=2/2 spoken-in-agent=0 spoken-in-working=0 reopen=3/3");
    drop(private);
    drop(agent);
    drop(engine);
    // Every root in the retired-roots table moves; manifest and settings change, source bytes do not.
    for (from, to) in manifest["retired_roots"].as_object().unwrap() {
        if let Some(to) = to.as_str() {
            if root.join(from).exists() {
                fs::rename(root.join(from), root.join(to)).unwrap();
            }
            for path in &mut c.corpus.roots {
                if path == Path::new(from) {
                    *path = to.into();
                }
            }
        }
    }
    put(root, "ovrin.build.json", &manifest.to_string());
    calls.store(0, Ordering::SeqCst);
    let engine = open(root, c.clone(), calls.clone());
    let moved = engine.update(&[]).unwrap().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(moved.cost.chunks_embedded, 0);
    assert_eq!(moved.file_count, 300);
    println!(
        "retired-roots move files={}/300 embed_calls={} chunks_embedded={}",
        moved.file_count,
        calls.load(Ordering::SeqCst),
        moved.cost.chunks_embedded
    );
    // A policy narrowing is reflected by the next explicit checkpoint.
    c.corpus.roots.remove(0);
    drop(engine);
    let engine = open(root, c, calls);
    let narrowed = engine.update(&[]).unwrap().unwrap();
    assert_eq!(narrowed.file_count, 280);
    println!("narrowed checkpoint files=280/280 excluded=20/20");
    let mut blocked = plan.clone();
    blocked.apply_embedding_estimate(1_000_000_000, 200, 1.0);
    assert!(blocked.blocked);
    assert!(!blocked.will_write);
    assert_eq!(engine.generation_info().unwrap().unwrap().file_count, 280);
    println!(
        "over-limit plan refused={} reason={} generation unchanged",
        blocked.blocked,
        blocked.reasons.join("; ")
    );
}
#[test]
fn settings_refuse_python_and_gpu() {
    for command in [
        "[embedding]\nbackend='command'\ncommand=['python3','old.py']",
        "[embedding]\nbackend='command'\ncommand=['tool','--device','gpu']",
        "[embedding]\ndevice='cuda'",
    ] {
        let error = Config::from_toml(command).unwrap_err();
        assert!(error.to_string().contains("refused"));
        println!("settings refused: {error}");
    }
    for path in [
        include_str!("../lorengine.toml.example"),
        include_str!("../packaging/lorengine.toml.template"),
    ] {
        let c = Config::from_toml(path).unwrap();
        assert_eq!(c.embedding.backend, EmbeddingBackendKind::Static);
        assert_eq!(c.indexing.store, "light");
        assert!(!c.indexing.auto_index);
    }
}

#[test]
fn default_ledger_reader_follows_role_and_revocation_clears_views() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    put(
        root,
        "ovrin.build.json",
        r#"{"schema":"ovrin.namespace_build/v3","roots":[{"role":"memory","dir":"renamed-memory"}],"projects":{}}"#,
    );
    fs::create_dir(root.join("public")).unwrap();
    put(root, "renamed-memory/runs/voice/one/ledger.json", &json!([{"id":"one","capture":"approved ledgerquartz intent","sources":["voxtype:planted:0@1"]}]).to_string());
    let mut config = Config::default();
    config.corpus.roots = vec!["public".into()];
    config.indexing.policy_v2 = true;
    config.indexing.namespace_manifest = Some(root.join("ovrin.build.json"));
    let engine = Engine::open(root, config.clone()).unwrap();
    engine.update(&[]).unwrap();
    let (private, agent) = engine.words_store_paths();
    for path in [&private, &agent] {
        let view =
            LightStore::open_read_only(path, Instant::now() + Duration::from_secs(2)).unwrap();
        assert_eq!(view.manifest().unwrap().unwrap().chunk_count, 1);
    }
    drop(engine);
    put(root,"revoked.toml", "schema='lorengine.policy/v3'\nrule=[]\n[engine]\ndefault='never'\nmax_embed_bytes=1048576\n");
    config.indexing.policy_file = Some(root.join("revoked.toml"));
    Engine::open(root, config).unwrap().update(&[]).unwrap();
    for path in [&private, &agent] {
        let view =
            LightStore::open_read_only(path, Instant::now() + Duration::from_secs(2)).unwrap();
        assert_eq!(view.manifest().unwrap().unwrap().chunk_count, 0);
    }
    println!("default ledger role followed=1/1; policy revocation private/agent=0/0");
}

#[test]
fn staged_state_and_private_readers_do_not_write_corpus_home() {
    let corpus = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let words = tempfile::tempdir().unwrap();
    put(
        corpus.path(),
        "canon.md",
        "Staged kernel observability quartz.\n",
    );
    let mut config = Config::default();
    config.indexing.state_root = Some(state.path().to_path_buf());
    config.indexing.words_root = Some(words.path().to_path_buf());
    let engine = Engine::open(corpus.path(), config).unwrap();
    assert_eq!(
        engine.words_store_paths(),
        (
            words.path().join("private.sqlite"),
            words.path().join("agent.sqlite")
        )
    );
    engine.sync().unwrap();
    assert!(!corpus.path().join(".lorengine").exists());
    assert!(state.path().join(".lorengine/index/light.sqlite").is_file());
    assert!(
        engine
            .query("quartz", Default::default())
            .unwrap()
            .candidates_included
            > 0
    );
}

#[test]
fn native_checkpoint_replaces_only_changed_session_and_retains_census() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    put(
        root,
        "ovrin.build.json",
        r#"{"schema":"ovrin.namespace_build/v3","roots":[{"role":"constitution","dir":"canon"}],"projects":{}}"#,
    );
    put(root, "canon/rule.md", "Preserve the original source.\n");
    let mut policy = include_str!("../policy/policy-v3.toml")
        .split("[[private_source]]")
        .next()
        .unwrap()
        .to_string();
    policy.push_str("\n[[private_source]]\nkind='claude'\nplace='home:sessions/*.jsonl'\n");
    put(root, "policy.toml", &policy);
    for name in ["one", "two"] {
        put(root,&format!("sessions/{name}.jsonl"),&json!({"sessionId":name,"uuid":"one","message":{"role":"user","content":format!("{name} original checkpoint words")}}).to_string());
    }
    let mut c = Config::default();
    c.indexing.policy_v2 = true;
    c.indexing.namespace_manifest = Some(root.join("ovrin.build.json"));
    c.indexing.policy_file = Some(root.join("policy.toml"));
    c.corpus.roots = vec!["canon".into()];
    let calls = Arc::new(AtomicUsize::new(0));
    let e = open(root, c, calls.clone());
    e.update(&[]).unwrap();
    let (private, _) = e.words_store_paths();
    let row = || {
        let db = rusqlite::Connection::open(&private).unwrap();
        db.query_row("SELECT c.rowid FROM chunks c JOIN native_records n ON n.path=c.file_path WHERE n.source LIKE '%/two.jsonl'",[],|r|r.get::<_,i64>(0)).unwrap()
    };
    let stable = row();
    calls.store(0, Ordering::SeqCst);
    e.update(&[]).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(row(), stable);
    // A transcript read by another reader version is read again at the next checkpoint.
    let current = format!("reader-v{}:", lorengine::source_readers::READER_VERSION);
    let stamp = || -> String {
        rusqlite::Connection::open(&private)
            .unwrap()
            .query_row(
                "SELECT stamp FROM native_sources WHERE path LIKE '%/two.jsonl'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert!(stamp().starts_with(&current));
    rusqlite::Connection::open(&private)
        .unwrap()
        .execute(
            "UPDATE native_sources SET stamp=replace(stamp, ?1, 'reader-v1:') WHERE path LIKE '%/two.jsonl'",
            [&current],
        )
        .unwrap();
    let read_before = rusqlite::Connection::open(&private)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM native_records WHERE source LIKE '%/two.jsonl'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap();
    e.update(&[]).unwrap();
    assert!(
        stamp().starts_with(&current),
        "re-read under the current reader"
    );
    // The readers' counts of the pass are kept beside the private store.
    let saved: serde_json::Value = serde_json::from_slice(
        &std::fs::read(private.with_file_name("words.census.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        saved["reader_version"],
        lorengine::source_readers::READER_VERSION
    );
    assert!(saved["census"]["roots"]
        .as_array()
        .is_some_and(|r| !r.is_empty()));
    assert_eq!(
        rusqlite::Connection::open(&private)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM native_records WHERE source LIKE '%/two.jsonl'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        read_before
    );
    // The re-read may store its row anew; only a later change elsewhere must leave it alone.
    let stable = row();
    calls.store(0, Ordering::SeqCst);
    put(root,"sessions/one.jsonl",&json!({"sessionId":"one","uuid":"one","message":{"role":"user","content":"one changed checkpoint words"}}).to_string());
    e.update(&[]).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(row(), stable);
    put(
        root,
        "canon/rule.md",
        "Preserve source words and their locators.\n",
    );
    let m = e.update(&[root.join("canon/rule.md")]).unwrap().unwrap();
    let fresh = e.census().unwrap();
    let retained = m.policy_census.unwrap();
    for (rule, n) in fresh.by_rule.iter().filter(|(_, n)| n.chunks > 0) {
        assert_eq!(retained.by_rule.get(rule), Some(n));
    }
    println!("unchanged native session: rowid retained; changed session only: 1 embedding; census per indexed rule agrees");
}

#[test]
fn closed_native_original_never_substitutes_for_large_documents() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    put(
        root,
        "ovrin.build.json",
        r#"{"schema":"ovrin.namespace_build/v3","roots":[{"role":"constitution","dir":"canon"}],"projects":{}}"#,
    );
    for n in 0..20 {
        put(
            root,
            &format!("canon/topic{n}.md"),
            &format!(
                "# Nebula orchard\n{}",
                "Nebula orchard is documented here. ".repeat(80)
            ),
        );
    }
    let mut policy = include_str!("../policy/policy-v3.toml")
        .split("[[private_source]]")
        .next()
        .unwrap()
        .to_string();
    policy.push_str("\n[[private_source]]\nkind='claude'\nplace='home:sessions/*.jsonl'\n");
    put(root, "policy.toml", &policy);
    put(root,"sessions/one.jsonl",&json!({"sessionId":"native-share","uuid":"one","message":{"role":"user","content":"Nebula orchard: the original source statement must remain available beside the documents."}}).to_string());
    let mut c = Config::default();
    c.indexing.policy_v2 = true;
    c.indexing.namespace_manifest = Some(root.join("ovrin.build.json"));
    c.indexing.policy_file = Some(root.join("policy.toml"));
    c.corpus.roots = vec!["canon".into()];
    c.retrieval.token_budget = 600;
    let e = Engine::open(root, c).unwrap();
    e.update(&[]).unwrap();
    let pack = e.query("nebula orchard", Default::default()).unwrap();
    assert!(pack
        .primary_anchors
        .iter()
        .all(|a| a.session_id.as_deref() != Some("claude:native-share")));
    assert!(!serde_json::to_string(&pack)
        .unwrap()
        .contains("the original source statement must remain available"));
    assert!(pack.total_tokens_used <= pack.token_budget);
}
