//! L03 admission and checkpoint contracts; all private words are planted.
use lorengine::{
    config::{Config, EmbeddingBackendKind},
    engine::Engine,
    indexer, policy_v2,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
fn put(root: &Path, name: &str, text: &str) {
    let p = root.join(name);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}
fn fixture() -> (tempfile::TempDir, Config) {
    let t = tempfile::tempdir().unwrap();
    let m: Value = serde_json::from_str(include_str!("fixtures/namespace-v3.json")).unwrap();
    put(t.path(), "ovrin.build.json", &m.to_string());
    put(
        t.path(),
        "04_zavent/lorengine/src/lib.rs",
        "pub fn current() {}\n",
    );
    put(
        t.path(),
        "06_memory/runs/demo/reports/RESULT.md",
        "unread body\0",
    );
    let mut c = Config::default();
    c.indexing.policy_v2 = true;
    c.indexing.namespace_manifest = Some(t.path().join("ovrin.build.json"));
    c.corpus.roots = vec![".".into()];
    c.indexing.store = "light".into();
    c.embedding.backend = EmbeddingBackendKind::Hashing;
    (t, c)
}
#[test]
fn broad_namespace_cannot_admit_shadows_or_unknown_payloads() {
    let (t, c) = fixture();
    for p in [
        "backup/src/lib.rs",
        "backups/OUTCOME.md",
        "proof/src/lib.rs",
        "tests/fixtures/lib.rs",
        "snapshot/lib.rs",
        "generated/lib.rs",
        "src/lib.rs.before-20261025",
        "cargo-home/registry/src/lib.rs",
        "target-shared/src/lib.rs",
        "output.dump",
        "binary.exe",
    ] {
        put(
            t.path(),
            &format!("04_zavent/lorengine/{p}"),
            "cannot enter\n",
        );
    }
    let prepared = indexer::prepare(t.path(), &c, &[t.path().into()]).unwrap();
    assert_eq!(prepared.files.len(), 2); // manifest + the sole current source
    assert!(prepared
        .files
        .iter()
        .any(|f| f.path.ends_with("src/lib.rs")));
    let census = indexer::census(t.path(), &c, &[t.path().into()]).unwrap();
    assert_eq!(prepared.policy_census.as_ref(), Some(&census));
    assert_eq!(census.by_action["embed"].files, prepared.files.len() as u64);
    assert_eq!(
        census.by_action["embed"].chunks,
        prepared.chunks.len() as u64
    );
}
#[test]
fn listed_names_are_confined_and_no_body_is_read() {
    let (t, c) = fixture();
    put(t.path(), "06_memory/runs/demo/work/log.md", "unread body\0");
    put(
        t.path(),
        "06_memory/runs/demo/work/candidate/RESULT.md",
        "shadow\n",
    );
    std::os::unix::fs::symlink(
        "/etc/passwd",
        t.path().join("06_memory/runs/demo/reports/linked.md"),
    )
    .unwrap();
    let p = indexer::listed_pointers(t.path(), &c, "RESULT.md").unwrap();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].path, "06_memory/runs/demo/reports/RESULT.md");
    assert_eq!(p[0].side, "working");
    assert!(indexer::listed_pointers(t.path(), &c, "linked")
        .unwrap()
        .is_empty());
    assert!(indexer::listed_pointers(t.path(), &c, "log.md")
        .unwrap()
        .iter()
        .any(|p| p.path.ends_with("work/log.md")));
}
#[test]
fn selected_policy_change_updates_page_and_admission_with_manifest_present() {
    let (t, mut c) = fixture();
    let path = t.path().join("policy.toml");
    let original = include_str!("../policy/policy-v3.toml");
    fs::write(&path, original).unwrap();
    c.indexing.policy_file = Some(path.clone());
    let before = indexer::policy_page(t.path(), &c).unwrap();
    fs::write(&path,format!("{original}\n[[rule]]\nid='experiment-deny'\naction='never'\nside='working'\nplace='any:**/src/**'\nreason='Reviewed scope test'\nprune=true\n")).unwrap();
    let after = indexer::policy_page(t.path(), &c).unwrap();
    assert_ne!(before, after);
    assert!(after.contains("experiment-deny"));
    let census = indexer::census(t.path(), &c, &[t.path().into()]).unwrap();
    assert_eq!(census.by_action["embed"].files, 1);
    assert!(after.contains(&census.policy_sha256));
}
#[test]
fn workers_census_and_pointers_never_include_private_names_or_counts() {
    let (t, c) = fixture();
    for name in [
        "06_memory/runs/voice/planted/ledger.json",
        "06_memory/voice/planted/transcript.md",
        "06_memory/runs/voice/planted/audio.wav",
        "06_memory/runs/voice/planted/metadata.json",
        ".claude/projects/a/chat.jsonl",
        ".codex/sessions/a/chat.jsonl",
    ] {
        put(t.path(), name, "planted private material\n");
    }
    let census = indexer::census(t.path(), &c, &[t.path().into()]).unwrap();
    assert!(!census.by_side.contains_key("private"));
    let text = serde_json::to_string(&census).unwrap();
    assert!(!text.contains("planted/ledger"));
    assert!(!text.contains("planted/transcript"));
    assert!(!text.contains("planted/audio"));
    assert!(!text.contains("planted/metadata"));
    assert!(!text.contains("runs/voice/planted"));
    assert!(indexer::listed_pointers(t.path(), &c, "planted")
        .unwrap()
        .is_empty());
    let roots = policy_v2::load_roots(&t.path().join("ovrin.build.json")).unwrap();
    for name in [
        ".codex/sessions/a/chat.jsonl",
        ".local/share/voxtype/meetings/a/transcript.json",
    ] {
        let d = policy_v2::classify_in(
            &policy_v2::Metadata {
                path: name.into(),
                kind: "file".into(),
                bytes: 10,
                visibility: None,
                material_class: None,
            },
            &roots,
        );
        assert_eq!(
            (d.admission.as_str(), d.side.as_str()),
            ("embed", "private")
        );
    }
}
#[test]
fn policy_narrowing_reconciles_all_old_paths_even_on_partial_checkpoint() {
    let (t, mut c) = fixture();
    let p = t.path().join("policy.toml");
    let original = include_str!("../policy/policy-v3.toml");
    fs::write(&p, original).unwrap();
    c.indexing.policy_file = Some(p.clone());
    let first = Engine::open(t.path(), c.clone())
        .unwrap()
        .update(&[])
        .unwrap()
        .unwrap();
    put(
        t.path(),
        "06_memory/runs/demo/OUTCOME.md",
        "retained kernel outcome\n",
    );
    fs::write(&p,format!("{original}\n[[rule]]\nid='deny-source'\naction='never'\nside='working'\nplace='any:**/src/**'\nreason='Reviewed scope change'\nprune=true\n")).unwrap();
    let next = Engine::open(t.path(), c.clone())
        .unwrap()
        .update(&[t.path().join("06_memory/runs/demo/OUTCOME.md")])
        .unwrap()
        .unwrap();
    assert_ne!(
        first.policy_census.unwrap().policy_sha256,
        next.policy_census.as_ref().unwrap().policy_sha256
    );
    let names = lorengine::light_store::LightStore::open(
        &lorengine::store::Store::with_backend(t.path(), true).light_path(),
    )
    .unwrap();
    // The active manifest and source table agree; no revoked code remains eligible.
    assert!(!names
        .files()
        .unwrap()
        .iter()
        .any(|f| f.path.ends_with("src/lib.rs")));
    assert!(next.file_count > 0);
}
#[test]
fn full_cpu_build_and_one_file_checkpoint_are_finite() {
    let (t, c) = fixture();
    for i in 0..300 {
        put(
            t.path(),
            &format!("04_zavent/lorengine/src/f{i}.rs"),
            &format!("pub const V{i}: u64 = {i};\n"),
        );
    }
    let e = Engine::open(t.path(), c).unwrap();
    let start = Instant::now();
    let initial = e.update(&[]).unwrap().unwrap();
    let build = start.elapsed();
    put(
        t.path(),
        "04_zavent/lorengine/src/lib.rs",
        "pub fn changed() {}\n",
    );
    assert_eq!(
        e.generation_info().unwrap().unwrap().generation_id,
        initial.generation_id
    );
    let start = Instant::now();
    let next = e.update(&[]).unwrap().unwrap();
    assert!(start.elapsed() < Duration::from_secs(5));
    let relation =
        lorengine::planes::episodes::relation_path(&t.path().join(".lorengine/index/light.sqlite"));
    let relation_generation: String = rusqlite::Connection::open(relation)
        .unwrap()
        .query_row("SELECT generation FROM meta", [], |r| r.get(0))
        .unwrap();
    assert_eq!(relation_generation, next.generation_id);
    assert_eq!(next.cost.files_embedded, 1);
    assert!(next.cost.peak_resident_bytes < 2 * 1024 * 1024 * 1024);
    println!(
        "governed CPU build={build:?}; one-file checkpoint={:?}; cost={}",
        start.elapsed(),
        json!(next.cost)
    );
}

#[test]
fn daemon_is_single_instance_and_off_creates_no_socket() {
    use lorengine::{
        daemon,
        protocol::{self, RequestType},
        service_state,
    };
    use std::sync::Arc;
    let (t, c) = fixture();
    service_state::unlock(t.path()).unwrap();
    let socket = c.socket_path(t.path());
    let e = Arc::new(Engine::open(t.path(), c.clone()).unwrap());
    let owned = Arc::clone(&e);
    let thread = std::thread::spawn(move || daemon::run(owned));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !socket.exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(matches!(
        daemon::run(Arc::clone(&e)),
        Err(lorengine::Error::MutationBusy)
    ));
    let _: Value = protocol::call(
        &socket,
        RequestType::Shutdown,
        &json!({}),
        c.daemon.max_frame_bytes,
        Duration::from_secs(2),
    )
    .unwrap();
    thread.join().unwrap().unwrap();
    assert!(!socket.exists());
    service_state::lock(t.path(), "planted off").unwrap();
    assert!(matches!(
        daemon::run(e),
        Err(lorengine::Error::LockedOff(_))
    ));
    assert!(!socket.exists());
}

#[test]
fn two_projects_race_for_one_user_daemon_before_engine_or_project_state() {
    use std::{
        os::unix::fs::MetadataExt,
        process::{Child, Command, Stdio},
        sync::{Arc, Barrier},
    };
    struct Owned(Child);
    impl Drop for Owned {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    for root in [a.path(), b.path()] {
        fs::write(
            root.join(".lorengine.toml"),
            "[embedding]\nbackend='hashing'\n",
        )
        .unwrap();
        // This fixture is explicitly unlocked; no global/off-state edits.
        lorengine::service_state::unlock(root).unwrap();
    }
    let barrier = Arc::new(Barrier::new(3));
    let starters = [a.path(), b.path()].map(|root| {
        let root = root.to_path_buf();
        let barrier = Arc::clone(&barrier);
        std::thread::spawn(move || {
            barrier.wait();
            Owned(
                Command::new(env!("CARGO_BIN_EXE_lorengd"))
                    .arg("--project")
                    .arg(root)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap(),
            )
        })
    });
    barrier.wait();
    let [one, two] = starters;
    let mut children = [one.join().unwrap(), two.join().unwrap()];
    let deadline = Instant::now() + Duration::from_secs(5);
    let loser = loop {
        if let Some(i) = (0..2).find(|i| children[*i].0.try_wait().unwrap().is_some()) {
            break i;
        }
        assert!(Instant::now() < deadline, "second daemon did not refuse");
        std::thread::sleep(Duration::from_millis(5));
    };
    let winner = 1 - loser;
    assert!(!children[loser].0.try_wait().unwrap().unwrap().success());
    use std::io::Read;
    let mut message = String::new();
    children[loser]
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut message)
        .unwrap();
    assert!(message.contains("already owns this user"), "{message}");
    let roots = [a.path(), b.path()];
    let loser_root = roots[loser];
    let winner_root = roots[winner];
    assert!(!loser_root.join(".lorengine/lorengd.pid").exists());
    assert!(!loser_root.join(".lorengine/index").exists());
    let socket = Config::default().socket_path(winner_root);
    while !socket.exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(children[winner].0.try_wait().unwrap().is_none());
    let pid = winner_root.join(".lorengine/lorengd.pid");
    let inode = fs::metadata(&pid).unwrap().ino();
    let _: Value = lorengine::protocol::call(
        &socket,
        lorengine::protocol::RequestType::Shutdown,
        &json!({}),
        16 * 1024 * 1024,
        Duration::from_secs(2),
    )
    .unwrap();
    assert!(children[winner].0.wait().unwrap().success());
    assert_eq!(fs::metadata(&pid).unwrap().ino(), inode);
    // Acquire again after graceful shutdown: the original inode is still the fence.
    let mut next = Owned(
        Command::new(env!("CARGO_BIN_EXE_lorengd"))
            .arg("--project")
            .arg(winner_root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !socket.exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(fs::metadata(&pid).unwrap().ino(), inode);
    let _: Value = lorengine::protocol::call(
        &socket,
        lorengine::protocol::RequestType::Shutdown,
        &json!({}),
        16 * 1024 * 1024,
        Duration::from_secs(2),
    )
    .unwrap();
    assert!(next.0.wait().unwrap().success());
    // Exercise the actual production idle setting and release the per-user fence
    // without a shutdown request or signal from the test.
    assert_eq!(lorengine::daemon::IDLE_EXIT_AFTER, Duration::from_secs(30));
    let started = Instant::now();
    let mut idled = Owned(
        Command::new(env!("CARGO_BIN_EXE_lorengd"))
            .arg("--project")
            .arg(winner_root)
            .env("RUST_LOG", "lorengine=info")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = started + lorengine::daemon::IDLE_EXIT_AFTER + Duration::from_secs(5);
    loop {
        if let Some(exit) = idled.0.try_wait().unwrap() {
            assert!(exit.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "unused daemon did not exit by itself"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(started.elapsed() >= lorengine::daemon::IDLE_EXIT_AFTER);
    let mut logs = String::new();
    idled
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut logs)
        .unwrap();
    assert!(logs.contains("no_clients_or_work"), "{logs}");
    assert!(
        logs.contains("idle_timeout_ms") && logs.contains("30000"),
        "{logs}"
    );
    assert!(!socket.exists());
    assert_eq!(fs::metadata(&pid).unwrap().ino(), inode);
    let other_socket = Config::default().socket_path(loser_root);
    let mut successor = Owned(
        Command::new(env!("CARGO_BIN_EXE_lorengd"))
            .arg("--project")
            .arg(loser_root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !other_socket.exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let _: Value = lorengine::protocol::call(
        &other_socket,
        lorengine::protocol::RequestType::Shutdown,
        &json!({}),
        16 * 1024 * 1024,
        Duration::from_secs(2),
    )
    .unwrap();
    assert!(successor.0.wait().unwrap().success());
    println!("two projects started together: one owner; unused daemon exited at {:?} by itself, logged no_clients_or_work/30000ms, removed socket, retained pid inode, and released the user fence for the other project", started.elapsed());
}

#[test]
fn checkpoints_stop_at_record_boundaries_but_explicit_names_remain_discoverable() {
    let (t, c) = fixture();
    for i in 0..500 {
        put(
            t.path(),
            &format!("06_memory/runs/demo/work/deep/record{i}.md"),
            "unread body\0",
        );
    }
    let census = indexer::census(t.path(), &c, &[t.path().into()]).unwrap();
    assert!(!census.explanations.keys().any(|p| p.contains("work/deep/")));
    assert_eq!(
        census
            .explain("06_memory/runs/demo/work")
            .unwrap()
            .admission,
        "list_only"
    );
    let pointers = indexer::listed_pointers(t.path(), &c, "record499.md").unwrap();
    assert!(pointers
        .iter()
        .any(|p| p.path.ends_with("work/deep/record499.md")));
}
#[test]
fn build_caches_and_outputs_are_pruned_wherever_they_sit() {
    let (t, c) = fixture();
    let policy = lorengine::corpus::CorpusPolicy::new(t.path(), &c).unwrap();
    for base in ["04_zavent/lorengine", "06_memory/runs/demo/work"] {
        for dir in [
            "cargo-home-helper/registry/src",
            "cargo_home_b/registry/src",
            ".cargo/registry/src",
            "target-helper/release",
            "cmake-build-debug",
            "_build",
            "Game/DerivedDataCache/VT",
            "Game/Intermediate/Build",
            "Game/Saved/Config",
            "Game/Binaries/Linux",
        ] {
            let path = t.path().join(base).join(dir);
            put(&path, "lib.rs", "cannot enter\n");
            assert!(!policy.should_descend(&path), "{base}/{dir} must be pruned");
            assert!(!policy.should_index(&path.join("lib.rs")).unwrap());
        }
    }
    // Authored Unreal content, campaign records and source folders whose names only begin like
    // build output keep their admission.
    for (name, action) in [
        ("04_zavent/lorengine/build-info/src/lib.rs", "embed"),
        ("04_zavent/lorengine/build_support/src/lib.rs", "embed"),
        ("04_zavent/lorengine/target_spec/src/lib.rs", "embed"),
        ("04_zavent/lorengine/builds/src/lib.rs", "embed"),
        ("04_zavent/lorengine/Game/Content/README.md", "embed"),
        (
            "06_memory/runs/demo/work/Game/Content/Input/IMC.uasset",
            "list_only",
        ),
        ("06_memory/runs/demo/work/P04/COMMANDS.md", "list_only"),
        ("06_memory/runs/demo/OUTCOME.md", "embed"),
    ] {
        put(t.path(), name, "kept\n");
        let path = t.path().join(name);
        if action == "embed" {
            assert!(policy.should_descend(path.parent().unwrap()), "{name}");
        }
        let d = policy.file_decision(&path).unwrap().unwrap();
        assert_eq!(d.admission, action, "{name}");
    }
}
