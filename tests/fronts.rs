use lorengine::{config::Config, engine::Engine, indexer, policy_v2};
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

struct Fixture {
    dir: tempfile::TempDir,
    config: Config,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("ovrin.build.json"),
            include_str!("fixtures/namespace-v3.json"),
        )
        .unwrap();
        fs::create_dir_all(dir.path().join("00_constitution")).unwrap();
        // Discover the role rather than assuming the fixture's numbered spelling.
        let roots = policy_v2::load_roots(&dir.path().join("ovrin.build.json")).unwrap();
        let core = dir.path().join(&roots.roles["constitution"]);
        fs::create_dir_all(&core).unwrap();
        fs::write(
            core.join("canon.md"),
            "# Aurora\nThe aurora memory kernel preserves source locators.\n",
        )
        .unwrap();
        let mut config = Config::default();
        config.indexing.policy_v2 = true;
        config.indexing.namespace_manifest = Some(dir.path().join("ovrin.build.json"));
        fs::write(
            dir.path().join("selected.toml"),
            toml::to_string(&config).unwrap(),
        )
        .unwrap();
        Self { dir, config }
    }
    fn call(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_lorengine"))
            .env_clear()
            .env("HOME", self.dir.path())
            .env("PATH", "/usr/bin")
            .env("XDG_RUNTIME_DIR", self.dir.path())
            .arg("--project")
            .arg(self.dir.path())
            .arg("--config")
            .arg(self.dir.path().join("selected.toml"))
            .args(args)
            .output()
            .unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        let out = self.call(args);
        assert!(
            out.status.success(),
            "{:?}: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn engine(&self) -> Engine {
        Engine::open(self.dir.path(), self.config.clone()).unwrap()
    }
}
#[test]
fn census_json_equals_library_and_tui_capture() {
    let f = Fixture::new();
    let expected = serde_json::to_value(f.engine().census().unwrap()).unwrap();
    assert_eq!(f.json(&["census", "--json"]), expected);
    let capture = f.json(&["tui", "--capture", "census"]);
    assert_eq!(capture["value"], expected);
    assert!(capture["screen"].to_string().contains("census"));
    assert!(!f.dir.path().join(".lorengine/lorengd.sock").exists());
}
#[test]
fn policy_page_and_explain_json_equal_library() {
    let f = Fixture::new();
    assert_eq!(
        f.json(&["policy", "page", "--json"]),
        Value::String(indexer::policy_page(f.dir.path(), &f.config).unwrap())
    );
    let census = f.engine().census().unwrap();
    let (path, decision) = census
        .explanations
        .iter()
        .find(|(p, _)| p.ends_with("canon.md"))
        .unwrap();
    assert_eq!(
        f.json(&["policy", "explain", path, "--json"]),
        serde_json::to_value(decision).unwrap()
    );
    let mut config = f.config.clone();
    let override_path = f.dir.path().join("policy.toml");
    fs::write(
        &override_path,
        "schema='lorengine.policy/v3'\nrule=[]\n[engine]\ndefault='never'\nmax_embed_bytes=524288\n",
    )
    .unwrap();
    config.indexing.policy_file = Some(override_path.clone());
    fs::write(
        f.dir.path().join("selected.toml"),
        toml::to_string(&config).unwrap(),
    )
    .unwrap();
    let selected = policy_v2::CompiledPolicy::load(&override_path).unwrap();
    let page = indexer::policy_page(f.dir.path(), &config).unwrap();
    assert!(page.contains(&selected.sha256));
    assert_eq!(f.json(&["policy", "--json"]), Value::String(page));
}
#[test]
fn plan_json_equals_library_and_refusal_exits_nonzero() {
    let mut f = Fixture::new();
    // Zero budget refuses before nondeterministic measured-rate sampling.
    f.config.indexing.max_files_per_job = 1;
    fs::write(
        f.dir.path().join("selected.toml"),
        toml::to_string(&f.config).unwrap(),
    )
    .unwrap();
    let plan = f.engine().plan_sync().unwrap();
    assert!(plan.blocked);
    let out = f.call(&["plan", "--json"]);
    assert!(!out.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        serde_json::to_value(plan).unwrap()
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("plan refused"));
}
#[test]
fn update_json_equals_library_manifest_and_direct_retrieval_is_grounded() {
    let f = Fixture::new();
    let actual = f.json(&["update", "--json"]);
    let engine = f.engine();
    assert_eq!(
        actual,
        serde_json::to_value(engine.generation_info().unwrap().unwrap()).unwrap()
    );
    // A no-change checkpoint preserves generation identity; cost measures this invocation.
    let again = f.json(&["update", "--json"]);
    assert_eq!(
        again,
        serde_json::to_value(engine.generation_info().unwrap().unwrap()).unwrap()
    );
    assert_eq!(again["generation_id"], actual["generation_id"]);
    struct Owned(std::process::Child);
    impl Drop for Owned {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut daemon = Owned(
        Command::new(env!("CARGO_BIN_EXE_lorengd"))
            .env_clear()
            .env("HOME", f.dir.path())
            .env("PATH", "/usr/bin")
            .env("LORENGINE_CONFIG", f.dir.path().join("selected.toml"))
            .arg("--project")
            .arg(f.dir.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let socket = f.config.socket_path(f.dir.path());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !socket.exists() && std::time::Instant::now() < deadline {
        assert!(daemon.0.try_wait().unwrap().is_none());
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let result = f.json(&["query", "aurora memory kernel", "--json"]);
    assert!(result["candidates_included"].as_u64().unwrap() > 0);
    let anchor = result["authority_anchors"]
        .as_array()
        .unwrap()
        .iter()
        .chain(result["primary_anchors"].as_array().unwrap())
        .next()
        .unwrap();
    assert!(anchor["file_path"].as_str().unwrap().ends_with("canon.md"));
    assert!(anchor["snippet"]["content"]
        .as_str()
        .unwrap()
        .contains("aurora"));
    assert!(anchor["source_reference"].is_object());
    println!(
        "direct CLI grounded retrieval: {}:{}-{}; included {}",
        anchor["file_path"],
        anchor["snippet"]["line_start"],
        anchor["snippet"]["line_end"],
        result["candidates_included"]
    );
}
#[test]
fn decide_status_json_equals_library() {
    let f = Fixture::new();
    assert_eq!(
        f.json(&["decide", "status", "--json"]),
        json!({"installed":lorengine::decide::installed(),"baseline":"rust-rule","points":["admission","padding","turn-state"],"training_device":"cpu"})
    );
    assert_eq!(
        f.json(&["tui", "--capture", "decide"])["value"],
        f.json(&["decide", "--json"])
    );
    let out = f.call(&[
        "decide", "train", "--point", "unknown", "--set", "missing", "--out", "unused",
    ]);
    assert!(!out.status.success());
}
#[test]
fn architecture_diagram_matches_src_entries() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut entries: Vec<String> = fs::read_dir(root.join("src"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    let doc = fs::read_to_string(root.join("ARCHITECTURE.md")).unwrap();
    let mut nodes: Vec<String> = doc
        .lines()
        .filter_map(|l| {
            l.split_once("[\"")
                .map(|(_, v)| v.trim_end_matches("\"]").to_owned())
        })
        .collect();
    entries.sort();
    nodes.sort();
    assert_eq!(nodes, entries);
    println!(
        "diagram equals ls src: {} of {} entries",
        nodes.len(),
        entries.len()
    );
}

#[test]
fn decide_train_json_equals_saved_library_candidate_and_admit_equals_evaluation() {
    use lorengine::decide::{self, Candidate, Point, Rule};
    let f = Fixture::new();
    let set = f.dir.path().join("train.jsonl");
    let out = f.dir.path().join("candidate.json");
    let eval = f.dir.path().join("eval.jsonl");
    let bytes = b"{\"path\":\"a.rs\",\"label\":\"embed\",\"split_group\":\"train-a\"}\n{\"path\":\"a.bin\",\"label\":\"list_only\",\"split_group\":\"train-b\"}\n";
    fs::write(&set, bytes).unwrap();
    let actual = f.json(&[
        "decide",
        "train",
        "--point",
        "admission",
        "--set",
        set.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--json",
    ]);
    let candidate = Candidate::load(&out).unwrap();
    assert_eq!(actual, serde_json::to_value(&candidate).unwrap());
    let eval_bytes = b"{\"path\":\"b.rs\",\"label\":\"embed\",\"split_group\":\"eval-a\"}\n{\"path\":\"b.bin\",\"label\":\"list_only\",\"split_group\":\"eval-b\"}\n";
    fs::write(&eval, eval_bytes).unwrap();
    let expected = decide::admit(&candidate, &Rule(Point::Admission), eval_bytes).unwrap();
    let output = f.call(&[
        "decide",
        "admit",
        "--point",
        "admission",
        "--candidate",
        out.to_str().unwrap(),
        "--set",
        eval.to_str().unwrap(),
        "--json",
    ]);
    assert!(!output.status.success());
    let mut actual: Value = serde_json::from_slice(&output.stdout).unwrap();
    let mut expected = serde_json::to_value(expected).unwrap();
    // Separate invocations have different clocks; compare all non-clock values.
    for key in ["unix_seconds", "candidate_latency_ns", "rule_latency_ns"] {
        assert!(actual[key].is_number());
        actual.as_object_mut().unwrap().remove(key);
        expected.as_object_mut().unwrap().remove(key);
    }
    assert_eq!(actual, expected);
    assert!(String::from_utf8_lossy(&output.stderr).contains("admission refused"));
}

#[test]
fn retired_mcp_is_absent_from_cli_and_release_targets() {
    let temp = tempfile::tempdir().unwrap();
    let help = Command::new(env!("CARGO_BIN_EXE_lorengine"))
        .arg("--help")
        .current_dir(temp.path())
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(!String::from_utf8_lossy(&help.stdout)
        .to_ascii_lowercase()
        .contains("mcp"));
    for name in ["mcp", "mcp-config-preview"] {
        let refused = Command::new(env!("CARGO_BIN_EXE_lorengine"))
            .args([name, "unread-config.json"])
            .current_dir(temp.path())
            .output()
            .unwrap();
        assert_eq!(refused.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&refused.stderr).contains("unrecognized subcommand"));
        assert!(refused.stdout.is_empty());
    }
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);

    // Cargo cannot discover the retained historical adapter or declare a shipping MCP target.
    let cargo: toml::Value = toml::from_str(include_str!("../Cargo.toml")).unwrap();
    assert_eq!(cargo["package"]["autobins"].as_bool(), Some(false));
    for target in cargo["bin"].as_array().unwrap() {
        assert!(!target["name"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase()
            .contains("mcp"));
    }
    assert!(option_env!("CARGO_BIN_EXE_lorengine-mcp").is_none());
    assert!(option_env!("CARGO_BIN_EXE_lorengine_mcp").is_none());

    // Check the actual entry-point list consumed by the installer, including wrappers.
    let packaging = Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging");
    let shipped = Command::new("python")
        .args(["-I", "-c", "import json,sys; sys.path.insert(0,sys.argv[1]); from make_manifest import BINARIES,WRAPPERS; print(json.dumps(BINARIES+WRAPPERS))"])
        .arg(packaging)
        .output()
        .unwrap();
    assert!(
        shipped.status.success(),
        "{}",
        String::from_utf8_lossy(&shipped.stderr)
    );
    let entry_points: Vec<String> = serde_json::from_slice(&shipped.stdout).unwrap();
    assert!(!entry_points.is_empty());
    assert!(entry_points
        .iter()
        .all(|name| !name.to_ascii_lowercase().contains("mcp")));
}
#[test]
fn decision_jobs_are_reachable_only_through_their_explicit_command() {
    // The checkpoint decision job and its model/server helpers stay behind the explicit
    // evaluation example; no shipped hook, ask, TUI or checkpoint path names them.
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let job = root.join("src/decide/checkpoint");
    fn walk(dir: &Path, files: &mut Vec<std::path::PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(&root.join("src"), &mut files);
    assert!(files.iter().any(|p| p.starts_with(&job)));
    for path in files.iter().filter(|p| !p.starts_with(&job)) {
        let text = fs::read_to_string(path).unwrap();
        for marker in [
            "decide::checkpoint",
            "checkpoint::job",
            "47260",
            "/usr/bin/python",
            "/usr/bin/curl",
        ] {
            assert!(!text.contains(marker), "{} names {marker}", path.display());
        }
    }
    let decide = fs::read_to_string(root.join("src/decide.rs")).unwrap();
    assert_eq!(decide.matches("checkpoint").count(), 1);

    // The installer ships named binaries and wrappers only, never the evaluation example.
    let cargo: toml::Value = toml::from_str(include_str!("../Cargo.toml")).unwrap();
    assert_eq!(cargo["package"]["autobins"].as_bool(), Some(false));
    let shipped = Command::new("python")
        .args(["-I", "-c", "import json,sys; sys.path.insert(0,sys.argv[1]); from make_manifest import BINARIES,WRAPPERS; print(json.dumps(BINARIES+WRAPPERS))"])
        .arg(root.join("packaging"))
        .output()
        .unwrap();
    assert!(shipped.status.success());
    let entry_points: Vec<String> = serde_json::from_slice(&shipped.stdout).unwrap();
    assert!(!entry_points.is_empty());
    assert!(entry_points
        .iter()
        .all(|name| !name.contains("checkpoint_labels")));
}
