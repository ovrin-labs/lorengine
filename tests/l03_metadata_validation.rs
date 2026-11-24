//! Explicit, read-only metadata checks against named real working records.
//! Never part of routine fixture tests; no file bodies or private sources are read.
use lorengine::{
    config::Config,
    indexer,
    policy_v2::{self, CompiledPolicy, Metadata},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path};

#[test]
#[ignore = "explicit metadata-only run of the L05 pool and old Lorengine report pointers"]
fn validate_l05_pool_and_closed_campaign_pointers() {
    let home = Path::new("/example/operator");
    let round = home.join("06_memory/runs/lorengine/2026-10-25_memory_back");
    let pool = round.join("work/L05/pools/listed-records.json");
    let input = fs::read(&pool).unwrap();
    let input_sha = format!("{:x}", Sha256::digest(&input));
    let rows: Vec<Value> = serde_json::from_slice(&input).unwrap();
    assert_eq!(rows.len(), 150);
    let policy = CompiledPolicy::parse(include_str!("../policy/policy-v3.toml")).unwrap();
    let roots = policy_v2::load_roots(&home.join("ovrin.build.json")).unwrap();
    let mut output = Vec::new();
    let mut counts = BTreeMap::<String, u64>::new();
    for row in &rows {
        let path = row["locator"]["path"].as_str().unwrap();
        assert!(Path::new(path)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_))));
        let absolute = home.join(path);
        let mut link = false;
        let mut parent = absolute.as_path();
        while parent != home {
            if fs::symlink_metadata(parent).is_ok_and(|m| m.file_type().is_symlink()) {
                link = true;
            }
            parent = parent.parent().unwrap();
        }
        let meta = fs::symlink_metadata(&absolute);
        let regular = meta
            .as_ref()
            .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
            && !link;
        let kind = if regular { "file" } else { "non-regular" };
        let d = policy_v2::classify_with(
            &Metadata {
                path: path.into(),
                kind: kind.into(),
                bytes: meta.as_ref().map(|m| m.len()).unwrap_or(0),
                visibility: None,
                material_class: None,
            },
            &roots,
            &policy,
        );
        let eligibility = if !regular || d.side != "working" {
            "excluded"
        } else {
            match d.admission.as_str() {
                "embed" => "eligible",
                "list_only" => "list-only",
                _ => "excluded",
            }
        };
        *counts.entry(eligibility.into()).or_default() += 1;
        output.push(json!({"id":row["id"],"locator":row["locator"],"real_regular_file":regular,"symlink_in_path":link,"eligibility":eligibility,"rule":d.rule,"admission":d.admission,"side":d.side,"reason":d.reason}));
    }
    assert_eq!(
        input,
        fs::read(&pool).unwrap(),
        "pool changed during validation"
    );
    let record = json!({"schema":"lorengine.l03-listed-validation/v1","input_path":pool,"input_sha256":input_sha,"classifier_sha256":format!("{:x}",Sha256::digest(include_bytes!("../src/policy_v2.rs"))),"policy_sha256":policy.sha256,"manifest_sha256":roots.manifest_sha256,"manifest_index_sha256":roots.manifest_index_sha256,"method":"lstat for locators and ancestors; policy classification only; zero record bodies read; zero admission changes","summary":counts,"records":output});
    let path = round.join("work/L03/L05_listed_validation.json");
    let bytes = serde_json::to_vec_pretty(&record).unwrap();
    fs::write(&path, &bytes).unwrap();
    let sha = format!("{:x}", Sha256::digest(&bytes));
    fs::write(
        path.with_extension("json.sha256"),
        format!("{sha}  L05_listed_validation.json\n"),
    )
    .unwrap();
    println!(
        "L05 metadata validation: input={input_sha} output={sha} counts={}",
        json!(counts)
    );

    let campaign = "06_memory/runs/lorengine/2026-10-01_standalone_campaign";
    let files = [
        "reports/T08_independent_acceptance.md",
        "reports/T10_decision_class_evaluation.md",
        "reports/T07_integrate_and_stage.md",
    ];
    let mut c = Config::default();
    c.indexing.policy_v2 = true;
    c.indexing.namespace_manifest = Some(home.join("ovrin.build.json"));
    c.corpus.roots = vec![campaign.into()];
    let mut results = Vec::new();
    for file in files {
        let path = format!("{campaign}/{file}");
        assert!(fs::symlink_metadata(home.join(&path)).unwrap().is_file());
        let name = Path::new(file).file_name().unwrap().to_str().unwrap();
        let pointers = indexer::listed_pointers(home, &c, name).unwrap();
        let pointer = pointers.iter().find(|p| p.path == path).unwrap();
        assert!(pointer
            .rule
            .contains("campaign_reports_reviews_work_scratch"));
        results.push(json!({"query":name,"pointer":pointer,"body_reads":0}));
    }
    fs::write(round.join("evidence/L03/real-pointer-proof.json"),serde_json::to_vec_pretty(&json!({"policy_sha256":policy.sha256,"method":"directory entries and lstat only; no record contents opened","results":results})).unwrap()).unwrap();
}

#[test]
#[ignore = "explicit bounded CPU build of the real working kernel; no private reader"]
fn real_working_kernel_build() {
    use lorengine::{corpus::CorpusPolicy, engine::Engine};
    use std::time::Instant;
    let home = Path::new("/example/operator");
    let round = home.join("06_memory/runs/lorengine/2026-10-25_memory_back");
    let state = tempfile::tempdir_in(round.join("work/L03")).unwrap();
    let text = fs::read_to_string(home.join(".config/lorengine/working.toml")).unwrap();
    let mut config = Config::from_toml(&text).unwrap();
    config.indexing.policy_file =
        Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("policy/policy-v3.toml"));
    config.indexing.state_root = Some(state.path().join("state"));
    config.indexing.words_root = Some(state.path().join("unused-private"));
    assert_eq!(config.embedding.device, "cpu");
    let policy = CorpusPolicy::new(home, &config).unwrap();
    let overall = Instant::now();
    let start = Instant::now();
    let plan = indexer::plan(home, &config, &[home.into()], "working-proof", None).unwrap();
    let preliminary = json!({"files_indexable":plan.files_indexable,"bytes_indexable":plan.bytes_indexable,"blocked":plan.blocked,"reasons":plan.reasons,"metadata_wall_seconds":start.elapsed().as_secs_f64()});
    fs::write(
        round.join("evidence/L03/working-plan.json"),
        serde_json::to_vec_pretty(&preliminary).unwrap(),
    )
    .unwrap();
    assert!(
        !plan.blocked,
        "working kernel exceeds its declared cap; inspect aggregate working-plan.json"
    );
    println!(
        "metadata preflight: files={} bytes={} wall_seconds={:.3}",
        plan.files_indexable,
        plan.bytes_indexable,
        start.elapsed().as_secs_f64()
    );
    let census_start = Instant::now();
    let census = indexer::census(home, &config, &[home.into()]).unwrap();
    println!(
        "census: files={} chunks={} wall_seconds={:.3}",
        census.indexed.files,
        census.indexed.chunks,
        census_start.elapsed().as_secs_f64()
    );
    fs::write(round.join("evidence/L03/working-census-summary.json"),serde_json::to_vec_pretty(&json!({"by_action":census.by_action,"indexed":census.indexed,"wall_seconds":census_start.elapsed().as_secs_f64()})).unwrap()).unwrap();
    assert!(!census.by_side.contains_key("private"));
    let mut projects = BTreeMap::<String, u64>::new();
    for (name, root) in &policy.namespace_roots().projects {
        projects.insert(
            name.clone(),
            census
                .explanations
                .iter()
                .filter(|(p, d)| d.admission == "embed" && p.starts_with(&format!("{root}/")))
                .count() as u64,
        );
    }
    let started = Instant::now();
    let working = config
        .indexing
        .state_root
        .as_ref()
        .unwrap()
        .join(".lorengine/index/light.sqlite");
    let engine = Engine::open(home, config).unwrap();
    // index_path commits the working scope only. Unlike update/sync it never calls sync_words.
    let manifest = engine.index_path(home).unwrap();
    let wall = started.elapsed().as_secs_f64();
    let relation_start = Instant::now();
    let side = lorengine::query_stores::spoken_side(None);
    assert!(lorengine::query_stores::may_observe_source(
        &side, &working, "working"
    ));
    // Same producer as update; no native private generation is opened here.
    let relations = lorengine::planes::episodes::checkpoint(&working, None, None, home).unwrap();
    assert_eq!(relations.generation, manifest.generation_id);
    let relation_seconds = relation_start.elapsed().as_secs_f64();
    println!(
        "working relations: seconds={relation_seconds:.3} sources={} sessions={} edges={} skipped={}",
        relations.sources, relations.sessions, relations.edges, relations.skipped
    );
    let relation_db = rusqlite::Connection::open_with_flags(
        lorengine::planes::episodes::relation_path(&working),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let persisted: (String, Option<String>, usize, usize) = relation_db.query_row(
        "SELECT generation,working_generation,(SELECT count(*) FROM sessions),(SELECT count(*) FROM edges) FROM meta",
        [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    ).unwrap();
    assert_eq!(
        persisted,
        (
            relations.generation.clone(),
            None,
            relations.sessions,
            relations.edges
        )
    );
    drop(relation_db);
    // Empty admitted files are file records with zero chunks, not omissions.
    let selected_files = census.by_action.get("embed").map_or(0, |c| c.files);
    let same = manifest.file_count == selected_files
        && manifest.file_count == plan.files_indexable
        && manifest.chunk_count == census.indexed.chunks;
    let record = json!({"policy_sha256":census.policy_sha256,"manifest_sha256":census.manifest_sha256,"manifest_index_sha256":census.manifest_index_sha256,"by_rule":census.by_rule,"by_type":census.by_type,"by_side":census.by_side,"by_action":census.by_action,"searchable_census":census.indexed,"census_embedded_files":selected_files,"index_files":manifest.file_count,"index_chunks":manifest.chunk_count,"census_index_equal":same,"projects_admitted_files":projects,"omissions":census.omissions,"wall_seconds":wall,"total_wall_seconds":overall.elapsed().as_secs_f64(),"preflight_files":plan.files_indexable,"preflight_bytes":plan.bytes_indexable,"cost":manifest.cost,"relations":relations,"relation_wall_seconds":relation_seconds,"private_reader_invocations":0,"whole_private_build":"awaiting authorised orchestrator seat"});
    fs::write(
        round.join("evidence/L03/working-build.json"),
        serde_json::to_vec_pretty(&record).unwrap(),
    )
    .unwrap();
    assert!(
        same,
        "namespace changed or census disagrees with built index; inspect working-build.json"
    );
    assert!(
        overall.elapsed().as_secs_f64() <= 180.0,
        "working build exceeds today's 180-second target"
    );
    println!(
        "real working kernel: files={} chunks={} wall_seconds={wall:.3} peak_rss_bytes={}",
        manifest.file_count, manifest.chunk_count, manifest.cost.peak_resident_bytes
    );
}
