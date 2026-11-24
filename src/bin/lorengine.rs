mod adapter;
mod terminal;
mod tui;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use lorengine::protocol::{self, PathRequest, PlanRequest, QueryRequest, RequestType};
use lorengine::service_state;
use lorengine::store::GenerationManifest;
use lorengine::types::{
    ContextPack, FileRecord, GenerationPrunePlan, GenerationPruneReceipt, HealthInfo, ModelState,
    QueryOptions, StatusInfo, WorkPlan,
};
use lorengine::{Error, Result};
use serde::de::DeserializeOwned;
use serde::Serialize;

#[derive(Debug, Parser)]
#[command(name = "lorengine", version, about = "Local-first context retrieval")]
struct Args {
    #[arg(long, global = true)]
    project: Option<PathBuf>,
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[arg(long, global = true)]
    socket: Option<PathBuf>,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run one finite checkpoint update; a concurrent request is queued.
    Update {
        scopes: Vec<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Read governed stores, policy and launcher eligibility; no daemon or model.
    Governed {
        #[arg(long, default_value = "")]
        prompt: String,
        /// Open the actual read-only terminal view.
        #[arg(long)]
        tui: bool,
        /// Finite headless capture through production drawing and input dispatch.
        #[arg(long, requires = "tui")]
        capture: bool,
    },
    /// Open observational terminal UI; lifecycle and admission require explicit keys.
    Tui {
        /// Open the previous terminal UI.
        #[arg(long)]
        legacy: bool,
        /// Theme file, or `ansi` for the 16-colour fallback.
        #[arg(long)]
        theme: Option<String>,
        /// Finite capture of the production terminal view.
        #[arg(long, value_parser = ["open", "census", "policy", "plan", "decide"])]
        capture: Option<String>,
    },
    /// Answer a targeted question from the campaigns, voice and decisions stores, or from the
    /// namespace (the working index) and past agent sessions when named. Free words are read for
    /// dates, project names, store and kind; flags override them. Every line ends with its source
    /// (path and line or segment). No daemon, no model.
    Ask {
        /// The question, e.g. "what did he say about Lorengine on 2026-10-20 and 2026-10-21".
        question: Vec<String>,
        /// namespace, campaigns, voice, decisions, sessions; repeat or separate by commas.
        #[arg(long = "store", value_delimiter = ',')]
        stores: Vec<String>,
        /// Only passages about this project or tool, by name (e.g. qroc, Lorengine). The global
        /// `--project` is the project folder, as for every command.
        #[arg(long)]
        about: Option<String>,
        /// First date, YYYY-MM-DD.
        #[arg(long)]
        from: Option<String>,
        /// Last date, YYYY-MM-DD.
        #[arg(long)]
        to: Option<String>,
        /// Passage kind: campaign (with its verdict), outcome, result, rows, fault, deferred, task,
        /// passage, ledger, decision, memory, agents, skill, document, code, reference, typed;
        /// commas for several.
        #[arg(long)]
        kind: Option<String>,
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
        /// The directive file this session was handed; it opens the voice store when it names his voice notes.
        #[arg(long)]
        directive: Option<PathBuf>,
        /// Stores folder (default: the state folder's `stores`).
        #[arg(long)]
        stores_dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
        /// Also save the answer as one hand-off file for an agent and print its path.
        #[arg(long)]
        save: bool,
    },
    /// Rule-file passages that lean against his stated words since a date: candidates with both
    /// sources, never verdicts.
    Contradictions {
        /// First date of his words, YYYY-MM-DD (default: a week ago).
        #[arg(long)]
        since: Option<String>,
        /// A further rule file read for this run only (an archived copy, a draft); repeatable.
        #[arg(long = "rule-file")]
        rule_files: Vec<PathBuf>,
        #[arg(short = 'n', long, default_value_t = 15)]
        limit: usize,
        #[arg(long)]
        directive: Option<PathBuf>,
        #[arg(long)]
        stores_dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Build or inspect the query stores (campaigns, voice, decisions).
    Stores {
        #[command(subcommand)]
        command: adapter::stores::StoresCommand,
        #[arg(long, global = true)]
        stores_dir: Option<PathBuf>,
    },
    /// Inspect selected local state without contacting or starting a daemon.
    Inspect,
    /// Explicitly observe a remote unique active job; no operation or model startup.
    ActiveJob,
    /// Read active/recent process-local standing for this exact unique job ID.
    JobStatus {
        job_id: String,
    },
    /// Deliberately request cancellation of a freshly observed matching unique job.
    CancelJob {
        job_id: String,
        #[arg(long)]
        confirm: bool,
    },
    /// Compare bounded admitted raw sources against an explicit query generation; read-only.
    ObserveSources {
        #[arg(long)]
        generation: String,
        #[arg(long)]
        max_files: usize,
        #[arg(long)]
        max_bytes: u64,
    },
    Query {
        text: String,
        #[arg(short = 'n', long, default_value_t = 10)]
        limit: usize,
        #[arg(long)]
        code_only: bool,
        #[arg(long)]
        docs_only: bool,
        #[arg(long, value_parser = ["all", "code", "docs"])]
        scope: Option<String>,
        #[arg(long)]
        token_budget: Option<u32>,
        #[arg(long)]
        json: bool,
    },
    Refine {
        text: String,
        #[arg(short = 'n', long, default_value_t = 10)]
        limit: usize,
        #[arg(long = "exclude")]
        exclude_chunk_ids: Vec<String>,
        #[arg(long = "boost-path")]
        boost_paths: Vec<String>,
        #[arg(long = "exclude-path")]
        exclude_paths: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    Index {
        path: PathBuf,
        #[arg(long)]
        plan: bool,
    },
    Sync {
        #[arg(long)]
        plan: bool,
    },
    Plan {
        #[arg(default_value = "sync")]
        operation: String,
        path: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Read per-rule file/chunk counts; no model, store or daemon is opened.
    Census {
        #[arg(long)]
        json: bool,
    },
    /// Read admission rules or explain a path in the current census.
    Policy {
        #[command(subcommand)]
        command: Option<adapter::fronts::PolicyCommand>,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Inspect, train or evaluate a CPU decision candidate; never installs it.
    Decide {
        #[command(subcommand)]
        command: Option<adapter::fronts::DecideCommand>,
        #[arg(long, global = true)]
        json: bool,
    },
    Status,
    Health,
    Doctor,
    ListIndexed,
    GenerationInfo,
    Reembed,
    /// Legacy preview-only generation candidates; never deletes generations.
    PruneGenerations,
    /// Read-only typed retention preview; redirect/review JSON before applying.
    PlanPrune,
    /// Apply a reviewed regular saved plan, confirming its exact displayed plan ID.
    ApplyPrune {
        plan: PathBuf,
        #[arg(long)]
        confirm_plan: Option<String>,
    },
    StartDaemon,
    EnsureUp,
    StopDaemon,
    LockOff {
        #[arg(default_value = "operator lock")]
        reason: String,
    },
    Unlock,
    Orient,
}

#[derive(Debug, Serialize)]
struct Empty {}

fn main() {
    if let Err(error) = run() {
        let (class, message) = adapter::error_parts(&error);
        eprintln!(
            "{}",
            serde_json::json!({"error":{"code":class,"message":message}})
        );
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args = Args::parse();
    if let Commands::Governed {
        prompt,
        tui: terminal_view,
        capture,
    } = &args.command
    {
        let view = lorengine::light_store::GovernedView::read(
            &lorengine::instant_hooks::HookSettings::from_environment(),
            prompt,
        );
        if *terminal_view {
            return tui::governed(&view, *capture);
        }
        return print_json(&view);
    }
    match args.command {
        Commands::Ask {
            question,
            stores,
            about,
            from,
            to,
            kind,
            limit,
            directive,
            stores_dir,
            json,
            save,
        } => {
            let folder = adapter::stores::stores_folder(
                stores_dir.as_deref(),
                args.project.as_deref(),
                args.config.as_deref(),
            )?;
            return adapter::stores::ask(
                &folder,
                &question,
                &stores,
                about,
                from,
                to,
                kind,
                limit,
                directive.as_deref(),
                json,
                save,
            );
        }
        Commands::Contradictions {
            since,
            rule_files,
            limit,
            directive,
            stores_dir,
            json,
        } => {
            let folder = adapter::stores::stores_folder(
                stores_dir.as_deref(),
                args.project.as_deref(),
                args.config.as_deref(),
            )?;
            return adapter::stores::contradictions(
                &folder,
                since,
                &rule_files,
                limit,
                directive.as_deref(),
                json,
            );
        }
        Commands::Stores {
            command,
            stores_dir,
        } => {
            let folder = adapter::stores::stores_folder(
                stores_dir.as_deref(),
                args.project.as_deref(),
                args.config.as_deref(),
            )?;
            return adapter::stores::stores(command, &folder);
        }
        _ => {}
    }
    let root = discover_project(args.project.as_deref())?;
    let loaded = adapter::load(&root, args.config.as_deref(), args.socket.as_deref())?;
    let socket = loaded.config.socket_path(&root);
    let maximum = loaded.config.daemon.max_frame_bytes;
    let timeout = Duration::from_secs(loaded.config.daemon.client_timeout_seconds);

    if matches!(
        args.command,
        Commands::Query { .. }
            | Commands::Refine { .. }
            | Commands::Health
            | Commands::ActiveJob
            | Commands::JobStatus { .. }
            | Commands::CancelJob { .. }
            | Commands::PlanPrune
            | Commands::ApplyPrune { .. }
    ) {
        let state = service_state::read(&root)?;
        if state.locked {
            return Err(Error::LockedOff(state.reason));
        }
    }
    if args.socket.is_some()
        && matches!(
            args.command,
            Commands::StartDaemon | Commands::EnsureUp | Commands::Tui { .. }
        )
    {
        return Err(Error::UnsupportedCapability("socket override is read-only; persist a reviewed project config for lifecycle controls".into()));
    }
    match args.command {
        Commands::Census { json } => {
            adapter::fronts::output(&adapter::fronts::census(&root, &loaded.config)?, json)?;
        }
        Commands::Policy { command, json } => {
            let value = adapter::fronts::policy(&root, &loaded.config, command)?;
            adapter::fronts::output(&value, json)?;
        }
        Commands::Decide { command, json } => {
            adapter::fronts::decide(command, json)?;
        }
        Commands::Update { scopes, json } => {
            let engine = lorengine::engine::Engine::open(&root, loaded.config)?;
            let value = match engine.update(&scopes)? {
                Some(manifest) => serde_json::to_value(manifest)?,
                None => serde_json::json!({"queued": true}),
            };
            adapter::fronts::output(&value, json)?;
        }
        Commands::Governed { .. }
        | Commands::Ask { .. }
        | Commands::Contradictions { .. }
        | Commands::Stores { .. } => {
            unreachable!("handled before standing configuration reads")
        }
        Commands::Tui {
            legacy,
            theme,
            capture,
        } => {
            if let Some(view) = capture {
                return tui::fronts::capture(
                    &root,
                    &loaded.config,
                    loaded.source.as_deref(),
                    &view,
                );
            }
            if legacy {
                terminal::run(&root, &loaded.config, loaded.source.as_deref())?
            } else {
                tui::run(
                    &root,
                    &loaded.config,
                    loaded.source.as_deref(),
                    tui::Options { theme },
                )?
            }
        }
        Commands::ActiveJob => print_json(&adapter::active_job(&root, &loaded.config)?)?,
        Commands::JobStatus { job_id } => {
            print_json(&adapter::job_status(&root, &loaded.config, &job_id)?)?
        }
        Commands::CancelJob { job_id, confirm } => {
            if !confirm {
                return Err(Error::InvalidInput("cancel-job requires --confirm after observing the unique ID; no cancellation requested".into()));
            }
            print_json(&adapter::cancel_observed(&root, &loaded.config, &job_id)?)?;
        }
        Commands::ObserveSources {
            generation,
            max_files,
            max_bytes,
        } => {
            let observation = lorengine::store::Store::new(&root).observe_sources(
                Some(&generation),
                max_files,
                max_bytes,
            )?;
            print_json(&observation)?;
        }
        Commands::Inspect => print_json(&adapter::inspect(&root, &loaded)?)?,
        Commands::Query {
            text,
            limit,
            code_only,
            docs_only,
            scope,
            token_budget,
            json,
        } => {
            let (code_only, docs_only) = match scope.as_deref() {
                Some(_) if code_only || docs_only => {
                    return Err(Error::InvalidInput(
                        "use either --scope or legacy scope flags".into(),
                    ))
                }
                Some("code") => (true, false),
                Some("docs") => (false, true),
                _ => (code_only, docs_only),
            };
            adapter::validate_query(&text, limit, code_only, docs_only)?;
            let options = QueryOptions {
                limit,
                code_only,
                docs_only,
                token_budget,
                ..QueryOptions::default()
            };
            let response: ContextPack = if loaded.config.indexing.state_root.is_some() {
                lorengine::engine::Engine::open_query(&root, loaded.config)?
                    .query(text.trim(), options)?
            } else {
                call(
                    &socket,
                    maximum,
                    timeout,
                    RequestType::Query,
                    &QueryRequest {
                        query: text.trim().into(),
                        options,
                    },
                )?
            };
            if json {
                print_json(&response)?;
            } else {
                print_context(&response);
            }
        }
        Commands::Refine {
            text,
            limit,
            exclude_chunk_ids,
            boost_paths,
            exclude_paths,
            json,
        } => {
            adapter::validate_query(&text, limit, false, false)?;
            let response: ContextPack = call(
                &socket,
                maximum,
                timeout,
                RequestType::RefineQuery,
                &QueryRequest {
                    query: text.trim().into(),
                    options: QueryOptions {
                        limit,
                        exclude_chunk_ids,
                        boost_paths,
                        exclude_paths,
                        ..QueryOptions::default()
                    },
                },
            )?;
            if json {
                print_json(&response)?;
            } else {
                print_context(&response);
            }
        }
        Commands::Index { path, plan } => {
            if plan {
                let response: WorkPlan = call(
                    &socket,
                    maximum,
                    timeout,
                    RequestType::Plan,
                    &PlanRequest {
                        operation: "index".into(),
                        path: Some(path.to_string_lossy().to_string()),
                    },
                )?;
                print_json(&response)?;
            } else {
                let response: GenerationManifest = call(
                    &socket,
                    maximum,
                    timeout,
                    RequestType::IndexDelta,
                    &PathRequest {
                        path: path.to_string_lossy().to_string(),
                    },
                )?;
                print_json(&response)?;
            }
        }
        Commands::Sync { plan } => {
            if plan {
                let response: WorkPlan = call(
                    &socket,
                    maximum,
                    timeout,
                    RequestType::Plan,
                    &PlanRequest {
                        operation: "sync".into(),
                        path: None,
                    },
                )?;
                print_json(&response)?;
            } else {
                let response: GenerationManifest = if loaded.config.indexing.state_root.is_some() {
                    lorengine::engine::Engine::open(&root, loaded.config)?.sync()?
                } else {
                    call(&socket, maximum, timeout, RequestType::Sync, &Empty {})?
                };
                print_json(&response)?;
            }
        }
        Commands::Plan {
            operation,
            path,
            json,
        } if operation == "sync" && path.is_none() => {
            let engine = lorengine::engine::Engine::open(&root, loaded.config)?;
            let plan = engine.plan_sync()?;
            adapter::fronts::output(&plan, json)?;
            adapter::fronts::check_plan(&plan)?;
        }
        Commands::Plan {
            operation,
            path,
            json,
        } => {
            let response: WorkPlan = call(
                &socket,
                maximum,
                timeout,
                RequestType::Plan,
                &PlanRequest {
                    operation,
                    path: path.map(|value| value.to_string_lossy().to_string()),
                },
            )?;
            adapter::fronts::output(&response, json)?;
            adapter::fronts::check_plan(&response)?;
        }
        Commands::Status => print_json(&adapter::status(&root, &loaded)?)?,
        Commands::Health => {
            let response: HealthInfo =
                call(&socket, maximum, timeout, RequestType::Health, &Empty {})?;
            let mut value = serde_json::to_value(response)?;
            value["binding"] = adapter::inspect(&root, &loaded)?;
            print_json(&value)?;
        }
        Commands::Doctor => doctor(&root, &socket, maximum, timeout, loaded.source.as_deref())?,
        Commands::ListIndexed => {
            let response: Vec<FileRecord> = call(
                &socket,
                maximum,
                timeout,
                RequestType::ListIndexed,
                &Empty {},
            )?;
            print_json(&response)?;
        }
        Commands::GenerationInfo => {
            let response: Option<GenerationManifest> = call(
                &socket,
                maximum,
                timeout,
                RequestType::GenerationInfo,
                &Empty {},
            )?;
            print_json(&response)?;
        }
        Commands::Reembed => {
            let response: GenerationManifest =
                call(&socket, maximum, timeout, RequestType::Reembed, &Empty {})?;
            print_json(&response)?;
        }
        Commands::PlanPrune => {
            let plan: GenerationPrunePlan = call(
                &socket,
                maximum,
                timeout,
                RequestType::PlanPrune,
                &serde_json::json!({}),
            )?;
            print_json(&plan)?;
        }
        Commands::ApplyPrune { plan, confirm_plan } => {
            let plan = saved_prune_plan(&plan, confirm_plan.as_deref())?;
            let request = protocol::ApplyPruneRequest { plan };
            // Existing protocol::call connects before frame validation: preflight
            // the exact typed frame locally so oversized input sends no IPC.
            let envelope = protocol::request(RequestType::ApplyPrune, &request)?;
            protocol::write_frame(&mut Vec::new(), &envelope, maximum)?;
            let receipt: GenerationPruneReceipt =
                call(&socket, maximum, timeout, RequestType::ApplyPrune, &request)?;
            print_json(&receipt)?;
        }
        Commands::PruneGenerations => {
            let response: Vec<String> = call(
                &socket,
                maximum,
                timeout,
                RequestType::PruneGenerations,
                &Empty {},
            )?;
            print_json(&response)?;
        }
        Commands::StartDaemon => start_daemon(&root, &socket, loaded.source.as_deref())?,
        Commands::EnsureUp => {
            ensure_up(&root, &socket, maximum, timeout, loaded.source.as_deref())?
        }
        Commands::StopDaemon => {
            let response: serde_json::Value =
                call(&socket, maximum, timeout, RequestType::Shutdown, &Empty {})?;
            print_json(&response)?;
        }
        Commands::LockOff { reason } => {
            service_state::lock(&root, &reason)?;
            if socket.exists() {
                let _: std::result::Result<serde_json::Value, _> =
                    call(&socket, maximum, timeout, RequestType::Shutdown, &Empty {});
            }
            println!("locked off: {reason}");
        }
        Commands::Unlock => {
            service_state::unlock(&root)?;
            println!("unlocked");
        }
        Commands::Orient => {
            let mut binding = adapter::inspect(&root, &loaded)?;
            // Orient is disk-only; use health for an explicit daemon pulse.
            binding["health"] = serde_json::Value::Null;
            binding["status"] = binding
                .pointer("/observation/corpus")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            print_json(&binding)?;
        }
    }
    Ok(())
}

fn call<T: Serialize, R: DeserializeOwned>(
    socket: &Path,
    maximum: u64,
    timeout: Duration,
    request_type: RequestType,
    payload: &T,
) -> Result<R> {
    protocol::call(socket, request_type, payload, maximum, timeout)
}

// Bound untrusted saved input before shaping any daemon request. Plan identity is a
// deliberate review token, not an issuer signature; Store owns exact revalidation.
fn saved_prune_plan(path: &Path, confirmed: Option<&str>) -> Result<GenerationPrunePlan> {
    const MAX_SAVED_PLAN_BYTES: u64 = 1_048_576;
    let confirmed = confirmed.filter(|id| !id.is_empty()).ok_or_else(|| {
        Error::InvalidInput(
            "apply-prune requires --confirm-plan with the reviewed plan_id; no request sent".into(),
        )
    })?;
    #[cfg(not(target_os = "linux"))]
    return Err(Error::UnsupportedCapability(
        "safe nonblocking saved-plan input is supported on Linux only".into(),
    ));
    #[cfg(target_os = "linux")]
    {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        let invalid = |detail: String| {
            Error::InvalidInput(format!("saved prune plan: {detail}; no request sent"))
        };
        let metadata = fs::symlink_metadata(path).map_err(|e| invalid(e.to_string()))?;
        if !metadata.file_type().is_file() || metadata.len() > MAX_SAVED_PLAN_BYTES {
            return Err(invalid(
                "requires a non-symlink regular file of at most 1048576 bytes".into(),
            ));
        }
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        // O_PATH | O_NOFOLLOW binds identity without opening a FIFO/device driver,
        // even if a regular path was replaced after lstat. Keep this fd alive.
        let bound = fs::OpenOptions::new()
            .read(true)
            .custom_flags(0x200000 | 0x20000 | 0x800)
            .open(path)
            .map_err(|e| invalid(e.to_string()))?;
        let identity = bound.metadata().map_err(|e| invalid(e.to_string()))?;
        if !identity.file_type().is_file() || identity.len() > MAX_SAVED_PLAN_BYTES {
            return Err(invalid("bound input is nonregular or oversized".into()));
        }
        // Reopen only the held, verified regular inode. This proc fd spelling is
        // intentional; resolving the original pathname again would introduce a race.
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(0x800)
            .open(format!("/proc/self/fd/{}", bound.as_raw_fd()))
            .map_err(|e| invalid(e.to_string()))?;
        let opened = file.metadata().map_err(|e| invalid(e.to_string()))?;
        if !opened.file_type().is_file()
            || opened.len() > MAX_SAVED_PLAN_BYTES
            || opened.dev() != identity.dev()
            || opened.ino() != identity.ino()
        {
            return Err(invalid(
                "opened input is nonregular, oversized or changed identity".into(),
            ));
        }
        let mut bytes = Vec::new();
        file.take(MAX_SAVED_PLAN_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| invalid(e.to_string()))?;
        if bytes.len() as u64 > MAX_SAVED_PLAN_BYTES {
            return Err(invalid("input grew beyond 1048576 bytes".into()));
        }
        let plan: GenerationPrunePlan = serde_json::from_slice(&bytes)
            .map_err(|e| invalid(format!("malformed typed JSON: {e}")))?;
        if plan.plan_id != confirmed {
            return Err(invalid(
                "--confirm-plan does not match saved plan_id".into(),
            ));
        }
        Ok(plan)
    }
}

fn start_daemon(root: &Path, socket: &Path, config_source: Option<&Path>) -> Result<()> {
    let state = service_state::read(root)?;
    if state.locked {
        return Err(Error::LockedOff(state.reason));
    }
    if lorengine::transport::connect(socket).is_ok() {
        println!("daemon already accepts connections: {}", socket.display());
        return Ok(());
    }
    let current = std::env::current_exe().map_err(|source| Error::Io {
        path: PathBuf::from("/proc/self/exe"),
        source,
    })?;
    let daemon = current.with_file_name("lorengd");
    let log_dir = root.join(".lorengine");
    fs::create_dir_all(&log_dir).map_err(|source| Error::Io {
        path: log_dir.clone(),
        source,
    })?;
    fs::set_permissions(&log_dir, fs::Permissions::from_mode(0o700)).map_err(|source| {
        Error::Io {
            path: log_dir.clone(),
            source,
        }
    })?;
    let log_path = log_dir.join("lorengd.log");
    let stdout = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|source| Error::Io {
            path: log_path.clone(),
            source,
        })?;
    fs::set_permissions(&log_path, fs::Permissions::from_mode(0o600)).map_err(|source| {
        Error::Io {
            path: log_path.clone(),
            source,
        }
    })?;
    let stderr = stdout.try_clone().map_err(|source| Error::Io {
        path: log_path.clone(),
        source,
    })?;
    let mut command = Command::new(&daemon);
    if let Some(path) = config_source {
        command.env("LORENGINE_CONFIG", path);
    }
    command
        .arg("--project")
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .map_err(|source| Error::Io {
            path: daemon.clone(),
            source,
        })?;
    println!("daemon start requested");
    Ok(())
}

fn ensure_up(
    root: &Path,
    socket: &Path,
    maximum: u64,
    timeout: Duration,
    config_source: Option<&Path>,
) -> Result<()> {
    let quick = Duration::from_millis(250);
    if protocol::call::<_, HealthInfo>(socket, RequestType::Health, &Empty {}, maximum, quick)
        .is_ok()
    {
        println!("daemon healthy");
        return Ok(());
    }
    start_daemon(root, socket, config_source)?;
    let startup_timeout = timeout
        .min(Duration::from_secs(30))
        .max(Duration::from_secs(1));
    let deadline = Instant::now() + startup_timeout;
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
        if protocol::call::<_, HealthInfo>(socket, RequestType::Health, &Empty {}, maximum, quick)
            .is_ok()
        {
            println!("daemon healthy");
            return Ok(());
        }
    }
    Err(Error::Protocol(format!(
        "daemon did not become healthy; inspect {}",
        root.join(".lorengine/lorengd.log").display()
    )))
}

fn doctor(
    root: &Path,
    socket: &Path,
    maximum: u64,
    timeout: Duration,
    config_source: Option<&Path>,
) -> Result<()> {
    let state = service_state::read(root)?;
    let health =
        protocol::call::<_, HealthInfo>(socket, RequestType::Health, &Empty {}, maximum, timeout);
    let status =
        protocol::call::<_, StatusInfo>(socket, RequestType::Status, &Empty {}, maximum, timeout);
    print_json(&serde_json::json!({
        "project_root": root,
        "configuration": config_source,
        "service_state": state,
        "socket": socket,
        "socket_exists": socket.exists(),
        "health": health.as_ref().ok(),
        "health_error": health.as_ref().err().map(ToString::to_string),
        "status": status.as_ref().ok(),
        "status_error": status.as_ref().err().map(ToString::to_string),
    }))
}

fn semantic_notice(pack: &ContextPack) -> Option<String> {
    let receipt = pack.receipt.as_ref()?;
    let state = receipt.model_status.state;
    let warning = receipt
        .warnings
        .iter()
        .find(|w| w.contains("semantic plane unavailable"));
    if matches!(state, ModelState::Ready | ModelState::Unverified) && warning.is_none() {
        return None;
    }
    let detail = warning
        .cloned()
        .or_else(|| receipt.model_status.reasons.first().cloned())
        .unwrap_or_else(|| "semantic plane unavailable".into());
    Some(format!(
        "semantic: {} \u{2014} {}; lexical-only results",
        format!("{state:?}").to_lowercase(),
        detail
    ))
}

fn print_context(pack: &ContextPack) {
    if let Some(notice) = semantic_notice(pack) {
        println!("{notice}\n");
    }
    for anchor in &pack.authority_anchors {
        println!(
            "[authority {:.3}] {}:{}-{}\n{}\n",
            anchor.score,
            anchor.file_path,
            anchor.snippet.line_start,
            anchor.snippet.line_end,
            anchor.snippet.content
        );
    }
    for anchor in &pack.primary_anchors {
        println!(
            "[anchor {:.3}] {}:{}-{}\n{}\n",
            anchor.score,
            anchor.file_path,
            anchor.snippet.line_start,
            anchor.snippet.line_end,
            anchor.snippet.content
        );
    }
    for evidence in pack
        .supporting_evidence
        .iter()
        .chain(&pack.structural_neighbors)
    {
        println!(
            "[evidence {:.3}] {}:{}-{}\n{}\n",
            evidence.score,
            evidence.file_path,
            evidence.snippet.line_start,
            evidence.snippet.line_end,
            evidence.snippet.content
        );
    }
    eprintln!(
        "included {}/{} candidates; {} / {} estimated tokens",
        pack.candidates_included,
        pack.candidates_considered,
        pack.total_tokens_used,
        pack.token_budget
    );
}

fn print_json<T: Serialize + ?Sized>(value: &T) -> Result<()> {
    serde_json::to_writer_pretty(std::io::stdout().lock(), value)?;
    println!();
    Ok(())
}

fn discover_project(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return fs::canonicalize(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    let initial = std::env::current_dir().map_err(|source| Error::Io {
        path: PathBuf::from("."),
        source,
    })?;
    let mut current = initial.clone();
    loop {
        if current.join(".lorengine.toml").is_file()
            || current.join(".git").exists()
            || current.join("Cargo.toml").is_file()
            || current.join("build.zig").is_file()
        {
            return Ok(current);
        }
        if !current.pop() {
            return Ok(initial);
        }
    }
}

/// Entry point for the separately discoverable terminal binary.
pub fn tui_main() {
    #[derive(Parser)]
    #[command(
        name = "lorengine-tui",
        version,
        about = "Observational Lorengine terminal UI"
    )]
    struct TuiArgs {
        #[arg(long)]
        project: Option<PathBuf>,
        #[arg(long)]
        config: Option<PathBuf>,
        /// Open the previous terminal UI.
        #[arg(long)]
        legacy: bool,
        /// Theme file, or `ansi` for the 16-colour fallback.
        #[arg(long)]
        theme: Option<String>,
    }
    let args = TuiArgs::parse();
    let result = discover_project(args.project.as_deref()).and_then(|root| {
        let loaded = adapter::load(&root, args.config.as_deref(), None)?;
        if args.legacy {
            terminal::run(&root, &loaded.config, loaded.source.as_deref())
        } else {
            tui::run(
                &root,
                &loaded.config,
                loaded.source.as_deref(),
                tui::Options {
                    theme: args.theme.clone(),
                },
            )
        }
    });
    if let Err(error) = result {
        let (class, message) = adapter::error_parts(&error);
        eprintln!(
            "{}",
            serde_json::json!({"error":{"code":class,"message":message}})
        );
        std::process::exit(1);
    }
}
