use std::io::Cursor;
use std::os::unix::fs::PermissionsExt;

use lorengine::config::{AuthorityTier, Config};
use lorengine::engine::Engine;
use lorengine::protocol::{self, QueryRequest, RequestEnvelope, RequestType};
use lorengine::service_state;
use lorengine::types::{CorpusKind, QueryOptions};
use tempfile::TempDir;

#[test]
fn defaults_are_non_mutating_and_local() {
    let config = Config::default();
    assert!(!config.indexing.auto_index);
    assert_eq!(
        config.daemon.socket.to_string_lossy(),
        ".lorengine/lorengd.sock"
    );
    assert_eq!(config.daemon.max_frame_bytes, 16 * 1024 * 1024);
}

#[test]
fn strict_configuration_rejects_unknown_keys() {
    let error = Config::from_toml("[indexing]\nauto_index = false\nmagic = true\n")
        .expect_err("unknown key must fail closed");
    assert!(error.to_string().contains("unknown field"));
}

#[test]
fn configuration_rejects_unsafe_socket_paths() {
    let absolute = Config::from_toml("[daemon]\nsocket = \"/tmp/lorengd.sock\"\n")
        .expect_err("absolute socket paths must fail closed");
    assert!(absolute.to_string().contains("project-relative"));

    let escape = Config::from_toml("[daemon]\nsocket = \"../lorengd.sock\"\n")
        .expect_err("parent traversal must fail closed");
    assert!(escape.to_string().contains("parent traversal"));
}

#[test]
fn sync_plan_is_read_only() {
    let project = fixture_project();
    let mut config = Config::default();
    config.embedding.dimensions = 64;
    let engine = Engine::open(project.path(), config).unwrap();
    let plan = engine.plan_sync().unwrap();
    assert!(plan.files_indexable >= 3);
    assert!(!project.path().join(".lorengine/index").exists());
}

#[test]
fn chat_paths_are_independent_corpus_roots() {
    let project = fixture_project();
    let mut config = Config::default();
    config.corpus.roots = vec!["src".into()];
    config.corpus.chat_paths = vec!["conversations".into()];
    config.embedding.dimensions = 64;
    let engine = Engine::open(project.path(), config).unwrap();
    engine.sync().unwrap();
    let files = engine.list_indexed().unwrap();
    assert!(files.iter().any(|file| file.path == "src/lib.rs"));
    assert!(files
        .iter()
        .any(|file| file.path == "conversations/session-1.md"
            && file.corpus == CorpusKind::Conversation));
    assert!(!files.iter().any(|file| file.path == "README.md"));
}

#[test]
fn deleting_an_indexed_path_removes_only_that_scope() {
    let project = fixture_project();
    let mut config = Config::default();
    config.embedding.dimensions = 64;
    let engine = Engine::open(project.path(), config).unwrap();
    engine.sync().unwrap();
    std::fs::remove_file(project.path().join("src/lib.rs")).unwrap();
    engine
        .index_path(std::path::Path::new("src/lib.rs"))
        .unwrap();
    let paths = engine
        .list_indexed()
        .unwrap()
        .into_iter()
        .map(|file| file.path)
        .collect::<Vec<_>>();
    assert!(!paths.iter().any(|path| path == "src/lib.rs"));
    assert!(paths.iter().any(|path| path == "README.md"));
}

#[test]
fn operator_lock_blocks_mutation_and_is_private() {
    let project = fixture_project();
    service_state::lock(project.path(), "maintenance").unwrap();
    let state_path = project.path().join(".lorengine/service-state.json");
    let mode = std::fs::metadata(&state_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let mut config = Config::default();
    config.embedding.dimensions = 64;
    let engine = Engine::open(project.path(), config).unwrap();
    let error = engine
        .sync()
        .expect_err("locked service must reject mutation");
    assert!(error.to_string().contains("maintenance"));
}

#[test]
fn protocol_rejects_oversized_frames_before_body_read() {
    let mut bytes = Cursor::new((1024_u32).to_be_bytes().to_vec());
    let error = protocol::read_frame::<_, RequestEnvelope>(&mut bytes, 128)
        .expect_err("oversized frame must fail before allocation/read");
    assert!(error.to_string().contains("invalid frame length"));
}

#[test]
fn protocol_round_trip_preserves_request_name_and_binary_payload() {
    let envelope = protocol::request(
        RequestType::Query,
        &QueryRequest {
            query: "where is authority defined?".into(),
            options: QueryOptions {
                limit: 7,
                ..QueryOptions::default()
            },
        },
    )
    .unwrap();
    let mut bytes = Vec::new();
    protocol::write_frame(&mut bytes, &envelope, 16 * 1024 * 1024).unwrap();
    let decoded: RequestEnvelope =
        protocol::read_frame(&mut Cursor::new(bytes), 16 * 1024 * 1024).unwrap();
    assert_eq!(decoded.request_type, RequestType::Query);
    let payload: QueryRequest = protocol::decode_payload(&decoded.payload).unwrap();
    assert_eq!(payload.options.limit, 7);
}

#[test]
fn generation_state_is_private_and_tamper_evident() {
    let project = fixture_project();
    let mut config = Config::default();
    config.indexing.store = "json".into();
    config.embedding.dimensions = 64;
    let engine = Engine::open(project.path(), config).unwrap();
    let manifest = engine.sync().unwrap();

    let index = project.path().join(".lorengine/index");
    let generation = index.join("generations").join(&manifest.generation_id);
    assert_eq!(
        std::fs::metadata(&index).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(index.join("current"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(&generation).unwrap().permissions().mode() & 0o777,
        0o700
    );

    let chunks_path = generation.join("chunks.json");
    let mut chunks: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&chunks_path).unwrap()).unwrap();
    chunks[0]["content"] = serde_json::Value::String("tampered".into());
    std::fs::write(&chunks_path, serde_json::to_vec(&chunks).unwrap()).unwrap();
    let error = engine
        .status()
        .expect_err("tampered generation must not load");
    assert!(error.to_string().contains("digest mismatch"));
}

#[test]
fn sync_builds_a_dual_corpus_and_queries_authority() {
    let project = fixture_project();
    let mut config = Config::default();
    config.corpus.chat_paths = vec!["conversations".into()];
    config
        .authority
        .boost
        .insert("docs/governance/**".into(), AuthorityTier::Critical);
    config
        .authority
        .guarantees
        .insert("governance".into(), vec!["docs/governance".into()]);
    config.embedding.dimensions = 64;

    let engine = Engine::open(project.path(), config).unwrap();
    let plan = engine.plan_sync().unwrap();
    assert!(!plan.blocked);
    assert!(plan.files_indexable >= 3);
    let generation = engine.sync().unwrap();
    assert!(generation.chunk_count >= 3);

    let files = engine.list_indexed().unwrap();
    assert!(files
        .iter()
        .any(|file| file.corpus == CorpusKind::Conversation));
    assert!(files.iter().any(|file| file.corpus == CorpusKind::Project));

    let pack = engine
        .query(
            "What is the canonical governance rule for mutations?",
            QueryOptions {
                limit: 1,
                token_budget: Some(1_500),
                ..QueryOptions::default()
            },
        )
        .unwrap();
    assert!(pack.candidates_included > 0);
    assert!(pack
        .authority_anchors
        .iter()
        .any(|anchor| anchor.file_path.contains("docs/governance")));
}

#[test]
fn refine_path_exclusions_remove_the_entire_path_scope_before_ranking() {
    let project = fixture_project();
    let mut config = Config::default();
    config.embedding.dimensions = 64;
    let engine = Engine::open(project.path(), config).unwrap();
    engine.sync().unwrap();

    let pack = engine
        .query(
            "What is the mutation policy?",
            QueryOptions {
                limit: 10,
                exclude_paths: vec!["docs/governance".into()],
                ..QueryOptions::default()
            },
        )
        .unwrap();
    let retained_paths = pack
        .primary_anchors
        .iter()
        .map(|item| item.file_path.as_str())
        .chain(
            pack.authority_anchors
                .iter()
                .map(|item| item.file_path.as_str()),
        )
        .chain(
            pack.supporting_evidence
                .iter()
                .map(|item| item.file_path.as_str()),
        )
        .chain(
            pack.structural_neighbors
                .iter()
                .map(|item| item.file_path.as_str()),
        );

    assert!(!retained_paths
        .into_iter()
        .any(|path| { path == "docs/governance" || path.starts_with("docs/governance/") }));
}

#[test]
fn index_path_replaces_only_the_target_subtree() {
    let project = fixture_project();
    let mut config = Config::default();
    config.embedding.dimensions = 64;
    let engine = Engine::open(project.path(), config).unwrap();
    let first = engine.sync().unwrap();
    std::fs::write(
        project.path().join("src/lib.rs"),
        "pub fn answer() -> u32 { 43 }\n",
    )
    .unwrap();
    let second = engine
        .index_path(std::path::Path::new("src/lib.rs"))
        .unwrap();
    assert_ne!(first.generation_id, second.generation_id);
    let paths = engine
        .list_indexed()
        .unwrap()
        .into_iter()
        .map(|file| file.path)
        .collect::<Vec<_>>();
    assert!(paths.iter().any(|path| path == "README.md"));
    assert!(paths.iter().any(|path| path == "src/lib.rs"));
}

fn fixture_project() -> TempDir {
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join("src")).unwrap();
    std::fs::create_dir_all(project.path().join("docs/governance")).unwrap();
    std::fs::create_dir_all(project.path().join("conversations")).unwrap();
    std::fs::write(
        project.path().join("README.md"),
        "# Example\n\nA local sovereign context engine.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join("src/lib.rs"),
        "pub fn answer() -> u32 { 42 }\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join("docs/governance/mutations.md"),
        "# Mutation Policy\n\nEvery mutating sync must be planned first.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join("conversations/session-1.md"),
        "User: What did we decide?\nAssistant: Plan before mutation.\n",
    )
    .unwrap();
    project
}
