use super::tui::ipc::call;
use super::{adapter, ensure_up, Empty};
use lorengine::{
    client,
    config::Config,
    protocol::{PathRequest, PlanRequest, QueryRequest, RequestType},
    service_state,
    types::{ContextPack, ModelState, QueryOptions, WorkPlan},
    Error, Result,
};
use serde_json::{json, Value};
use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

struct Terminal(String);
impl Terminal {
    fn enter() -> Result<Self> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err(Error::InvalidInput(
                "TUI requires a native terminal (PTY)".into(),
            ));
        }
        let output = Command::new("stty")
            .arg("-g")
            .stdin(Stdio::inherit())
            .output()
            .map_err(|e| Error::Protocol(e.to_string()))?;
        if !output.status.success() {
            return Err(Error::Protocol("cannot read terminal mode".into()));
        }
        let guard = Self(String::from_utf8_lossy(&output.stdout).trim().into());
        let status = Command::new("stty")
            .args(["raw", "-echo", "min", "0", "time", "1"])
            .status()
            .map_err(|e| Error::Protocol(e.to_string()))?;
        if !status.success() {
            return Err(Error::Protocol("cannot set terminal mode".into()));
        }
        print!("\x1b[?1049h\x1b[?25l");
        Ok(guard)
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = Command::new("stty").arg(&self.0).status();
        print!("\x1b[?25h\x1b[?1049l");
        let _ = io::stdout().flush();
    }
}

// Source text and filenames are untrusted terminal content; never emit their escape sequences.
fn safe(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .collect()
}
fn key() -> Result<Option<u8>> {
    let mut b = [0];
    let count = io::stdin()
        .read(&mut b)
        .map_err(|e| Error::Protocol(e.to_string()))?;
    Ok((count != 0).then_some(b[0]))
}
fn prompt(label: &str) -> Result<Option<String>> {
    let mut bytes = Vec::new();
    loop {
        print!(
            "\x1b[999;1H\x1b[2K{}{}",
            safe(label),
            safe(&String::from_utf8_lossy(&bytes))
        );
        io::stdout()
            .flush()
            .map_err(|e| Error::Protocol(e.to_string()))?;
        let Some(pressed) = key()? else {
            continue;
        };
        match pressed {
            3 | 27 => return Ok(None),
            b'\r' | b'\n' => return Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
            127 | 8 => {
                bytes.pop();
            }
            b if b >= 32 && bytes.len() < 4096 => bytes.push(b),
            _ => (),
        }
    }
}
fn confirm(label: &str) -> Result<bool> {
    Ok(prompt(&format!("{label} Type YES: "))?.as_deref() == Some("YES"))
}

struct Admission {
    receiver: std::sync::mpsc::Receiver<Result<Value>>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Admission {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct View {
    observation: Value,
    message: String,
    query: String,
    scope: usize,
    options: QueryOptions,
    pack: Option<ContextPack>,
    rows: Vec<Value>,
    selected: usize,
    detail: bool,
    scroll: usize,
    preview: Option<WorkPlan>,
    job: Option<lorengine::types::JobReceipt>,
    admission: Option<Admission>,
}
impl View {
    fn observe(&mut self, root: &Path, config: &Config) {
        self.observation = match client::inspect(root, config) {
            Ok(value) => serde_json::to_value(value).unwrap_or(Value::Null),
            Err(error) => {
                let (code, message) = adapter::error_parts(&error);
                json!({"daemon":"degraded", "error":{"code":code,"message":message}})
            }
        };
    }
    fn query(&mut self, root: &Path, config: &Config, refine: bool) -> Result<()> {
        let lock = service_state::read(root)?;
        if lock.locked {
            return Err(Error::LockedOff(lock.reason));
        }
        self.options.code_only = self.scope == 1;
        self.options.docs_only = self.scope == 2;
        adapter::validate_query(
            &self.query,
            self.options.limit,
            self.options.code_only,
            self.options.docs_only,
        )?;
        let pack: ContextPack = call(
            &config.socket_path(root),
            config.daemon.max_frame_bytes,
            Duration::from_secs(config.daemon.client_timeout_seconds),
            if refine {
                RequestType::RefineQuery
            } else {
                RequestType::Query
            },
            &QueryRequest {
                query: self.query.trim().into(),
                options: self.options.clone(),
            },
        )?;
        self.rows.clear();
        for item in pack.authority_anchors.iter().chain(&pack.primary_anchors) {
            self.rows.push(serde_json::to_value(item)?);
        }
        for item in pack
            .supporting_evidence
            .iter()
            .chain(&pack.structural_neighbors)
        {
            self.rows.push(serde_json::to_value(item)?);
        }
        self.selected = 0;
        self.scroll = 0;
        self.message = format!(
            "{}{} results; {} / {} tokens. Receipt and warnings in detail.",
            semantic_notice(&pack)
                .map(|n| format!("{n} | "))
                .unwrap_or_default(),
            self.rows.len(),
            pack.total_tokens_used,
            pack.token_budget
        );
        self.pack = Some(pack);
        Ok(())
    }
    fn render(&self, root: &Path) -> Result<()> {
        let size = Command::new("stty")
            .arg("size")
            .stdin(Stdio::inherit())
            .output()
            .ok();
        let dims: Vec<usize> = size
            .as_ref()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .split_whitespace()
                    .filter_map(|v| v.parse().ok())
                    .collect()
            })
            .unwrap_or_default();
        let height = dims.first().copied().unwrap_or(24).max(8);
        let width = dims.get(1).copied().unwrap_or(80).max(20);
        let mut lines = vec![
            format!("LORENGINE | {}", root.display()),
            format!(
                "State: {} | freshness: {} | generation: {}",
                self.observation["daemon"],
                self.observation["freshness"],
                self.observation
                    .pointer("/corpus/generation_id")
                    .unwrap_or(&Value::Null)
            ),
            format!(
                "Query: {} | scope: {} | excluded chunks {} paths {} | boosts {}",
                self.query,
                ["all", "code", "docs"][self.scope],
                self.options.exclude_chunk_ids.len(),
                self.options.exclude_paths.len(),
                self.options.boost_paths.len()
            ),
            self.message.clone(),
            self.job
                .as_ref()
                .map(|job| {
                    format!(
                        "Last observed job {} | {} | {:?} | generation {:?}",
                        job.job_id, job.operation, job.state, job.generation_id
                    )
                })
                .unwrap_or_else(|| {
                    "Job: not observed; o explicitly observes, v reads exact known status".into()
                }),
        ];
        let body = if self.detail {
            if let Some(row) = self.rows.get(self.selected) {
                format!("SOURCE {}:{}-{}\n{}\nSOURCE REFERENCE (null means unknown native lineage)\n{}\nPROVENANCE\n{}\nRECEIPT\n{}\nOBSERVATION\n{}",
                    row["file_path"].as_str().unwrap_or("?"), row["snippet"]["line_start"], row["snippet"]["line_end"],
                    row["snippet"]["content"].as_str().unwrap_or(""),
                    serde_json::to_string_pretty(&row["source_reference"]).unwrap_or_default(),
                    serde_json::to_string_pretty(&row["provenance"]).unwrap_or_default(),
                    serde_json::to_string_pretty(&self.pack.as_ref().and_then(|p|p.receipt.as_ref())).unwrap_or_default(),
                    serde_json::to_string_pretty(&self.observation).unwrap_or_default())
            } else {
                format!(
                    "ADMISSION PREVIEW\n{}\nOBSERVATION\n{}",
                    serde_json::to_string_pretty(&self.preview).unwrap_or_default(),
                    serde_json::to_string_pretty(&self.observation).unwrap_or_default()
                )
            }
        } else {
            let mut text = String::new();
            if self.rows.is_empty() {
                text.push_str("No results. / search; r inspect disk; h request health.\n");
            }
            for (i, row) in self.rows.iter().enumerate() {
                text.push_str(&format!(
                    "{} {} {}:{}-{}\n",
                    if i == self.selected { ">" } else { " " },
                    if row["is_authority_anchor"] == true {
                        "AUTHORITY"
                    } else {
                        "source"
                    },
                    row["file_path"].as_str().unwrap_or("?"),
                    row["snippet"]["line_start"],
                    row["snippet"]["line_end"]
                ));
            }
            text
        };
        let wrapped: Vec<String> = safe(&body)
            .lines()
            .flat_map(|line| {
                let chars: Vec<char> = line.chars().collect();
                if chars.is_empty() {
                    vec![String::new()]
                } else {
                    chars
                        .chunks(width.saturating_sub(1))
                        .map(|c| c.iter().collect())
                        .collect()
                }
            })
            .collect();
        let offset = if self.detail {
            self.scroll.min(wrapped.len().saturating_sub(1))
        } else {
            self.selected.saturating_sub(height.saturating_sub(9))
        };
        lines.extend(
            wrapped
                .into_iter()
                .skip(offset)
                .take(height.saturating_sub(9)),
        );
        lines.push("/ search  j/k move  d detail  c scope  b boost  x chunk exclude  e path exclude  z reset".into());
        lines.push("o observe job  v job status  n cancel  r inspect  h health  a preview  y apply  s start  t stop  l lock  u unlock  q quit".into());
        print!("\x1b[H\x1b[2J");
        for line in lines.into_iter().take(height - 1) {
            print!(
                "{}\r\n",
                safe(&line).chars().take(width - 1).collect::<String>()
            );
        }
        io::stdout()
            .flush()
            .map_err(|e| Error::Protocol(e.to_string()))?;
        Ok(())
    }
}

pub fn run(root: &Path, config: &Config, config_source: Option<&Path>) -> Result<()> {
    let _terminal = Terminal::enter()?;
    let mut view = View {
        observation: Value::Null,
        message: "Opened observationally; no daemon or indexing started.".into(),
        query: String::new(),
        scope: 0,
        options: QueryOptions {
            limit: 5,
            ..QueryOptions::default()
        },
        pack: None,
        rows: Vec::new(),
        selected: 0,
        detail: false,
        scroll: 0,
        preview: None,
        job: None,
        admission: None,
    };
    view.observe(root, config);
    let mut redraw = true;
    let mut action_error = false;
    loop {
        if let Some(receiver) = view.admission.as_ref() {
            let finished = match receiver.receiver.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(Error::Protocol("admission client worker ended without result; observe known job status; no terminal state inferred".into()))),
            };
            if let Some(result) = finished {
                view.admission = None;
                let result_message = match result {
                    Ok(value) => format!(
                        "Admission completed: {}. v resolves known job standing.",
                        value["generation_id"]
                    ),
                    Err(error) => {
                        let (class, message) = adapter::error_parts(&error);
                        format!("Admission result {class}: {message}. v resolves known job standing; timeout/disconnect does not prove terminal cancellation.")
                    }
                };
                view.observe(root, config);
                view.observation["client_admission_result"] = Value::String(result_message.clone());
                if action_error {
                    view.message.push_str(
                        " | Admission result available in detail; v resolves job standing.",
                    );
                } else {
                    view.message = result_message;
                }
                redraw = true;
            }
        }
        if redraw {
            view.render(root)?;
            redraw = false;
        }
        let Some(pressed) = key()? else {
            continue;
        };
        redraw = true;
        action_error = false;
        if pressed == b'q' || pressed == 3 {
            return Ok(());
        }
        let result: Result<()> = (|| {
            let socket = config.socket_path(root);
            let max = config.daemon.max_frame_bytes;
            let timeout = Duration::from_secs(config.daemon.client_timeout_seconds);
            match pressed {
                b'/' => {
                    if let Some(query) = prompt("Search: ")? {
                        view.query = query;
                        view.detail = false;
                        view.query(root, config, false)?;
                    }
                }
                b'j' => {
                    if view.detail {
                        view.scroll += 1;
                    } else {
                        view.selected = (view.selected + 1).min(view.rows.len().saturating_sub(1));
                    }
                }
                b'k' => {
                    if view.detail {
                        view.scroll = view.scroll.saturating_sub(1);
                    } else {
                        view.selected = view.selected.saturating_sub(1);
                    }
                }
                b'd' | b'\r' => {
                    view.detail = !view.detail;
                    view.scroll = 0;
                }
                b'c' => {
                    view.scope = (view.scope + 1) % 3;
                    if !view.query.is_empty() {
                        view.query(root, config, false)?;
                    }
                }
                b'b' | b'x' | b'e' => {
                    if let Some(row) = view.rows.get(view.selected) {
                        if pressed == b'x' {
                            if let Some(id) = row["chunk_id"].as_str() {
                                view.options.exclude_chunk_ids.push(id.into());
                            }
                        } else if let Some(path) = row["file_path"].as_str() {
                            if pressed == b'b' {
                                view.options.boost_paths.push(path.into());
                            } else {
                                view.options.exclude_paths.push(path.into());
                            }
                        }
                        view.query(root, config, true)?;
                    }
                }
                b'z' => {
                    view.options = QueryOptions {
                        limit: 5,
                        ..QueryOptions::default()
                    };
                    if !view.query.is_empty() {
                        view.query(root, config, false)?;
                    }
                }
                b'r' => {
                    view.observe(root, config);
                    view.message =
                        "Disk inspection refreshed; freshness remains unknown unless reported."
                            .into();
                }
                b'o' => match adapter::active_job(root, config)? {
                    Some(job) => {
                        view.job = Some(job);
                        view.message = "Active unique job observed. n deliberately requests cancellation; v reads terminal standing.".into();
                    }
                    None => {
                        view.message = "No active job observed; absence is not a terminal receipt. Last observed ID retained for v.".into();
                    }
                },
                b'v' => {
                    if let Some(id) = view.job.as_ref().map(|job| job.job_id.clone()) {
                        let receipt = adapter::job_status(root, config, &id)?;
                        view.message = match receipt.state {
                            lorengine::types::JobState::Running => "Job Running; acknowledgement is not a terminal outcome.".into(),
                            lorengine::types::JobState::Cancelled => "Job terminal Cancelled at engine checkpoint; original mutation result remains authoritative.".into(),
                            lorengine::types::JobState::Completed => format!("Job terminal Completed; generation {:?}; completion won cancellation/publication race.", receipt.generation_id),
                            lorengine::types::JobState::Interrupted => "Job terminal Interrupted; inspect original mutation result; no cancellation/completion inferred.".into(),
                            _ => "Job standing is not a supported terminal result; inspect receipt.".into(),
                        };
                        view.job = Some(receipt);
                    } else {
                        view.message =
                            "No observed unique ID; o first. Operation labels are never IDs."
                                .into();
                    }
                }
                b'n' => {
                    if let Some(job) = view.job.clone() {
                        if job.state != lorengine::types::JobState::Running {
                            return Err(Error::InvalidInput(
                                "known job is terminal; no cancellation requested".into(),
                            ));
                        }
                        if confirm(&format!(
                            "Request cancellation of observed job {} ({})?",
                            job.job_id, job.operation
                        ))? {
                            view.job = Some(adapter::cancel_observed(root, config, &job.job_id)?);
                            view.message = "Cancellation acknowledged Running; pending, not terminal. v observes exact job outcome.".into();
                        } else {
                            view.message = "Cancellation request declined; no cancel sent.".into();
                        }
                    } else {
                        view.message =
                            "No observed unique ID; o first. No cancellation requested.".into();
                    }
                }
                b'h' => {
                    let health: Value =
                        call(&socket, max, timeout, RequestType::Health, &Empty {})?;
                    let status: Value =
                        call(&socket, max, timeout, RequestType::Status, &Empty {})?;
                    view.observation["health"] = health;
                    view.observation["status"] = status;
                    view.detail = true;
                    view.scroll = 0;
                    view.message = "Health and status requested explicitly.".into();
                }
                b'a' => {
                    if view.admission.is_some() {
                        return Err(Error::InvalidInput("admission request pending; observe/cancel/status before another preview".into()));
                    }
                    if let Some(path) = prompt("Admission path within project (preview only): ")? {
                        view.preview = None;
                        view.rows.clear();
                        view.pack = None;
                        let plan: WorkPlan = call(
                            &socket,
                            max,
                            timeout,
                            RequestType::Plan,
                            &PlanRequest {
                                operation: "index".into(),
                                path: Some(path),
                            },
                        )?;
                        view.message = format!("Admission preview: {} files, {} bytes; blocked={}. y requests explicit apply.", plan.files_indexable, plan.bytes_indexable, plan.blocked);
                        view.preview = Some(plan);
                        view.detail = true;
                        view.scroll = 0;
                    }
                }
                b'y' => {
                    if view.admission.is_some() {
                        return Err(Error::InvalidInput(
                            "admission request already pending".into(),
                        ));
                    }
                    if let Some(plan) = view.preview.take() {
                        if plan.blocked {
                            return Err(Error::InvalidInput("admission preview is blocked".into()));
                        }
                        if confirm(&format!(
                            "Admit {} ({} files / {} bytes)?",
                            plan.scope.display(),
                            plan.files_indexable,
                            plan.bytes_indexable
                        ))? {
                            let current: WorkPlan = call(
                                &socket,
                                max,
                                timeout,
                                RequestType::Plan,
                                &PlanRequest {
                                    operation: "index".into(),
                                    path: Some(plan.scope.to_string_lossy().into()),
                                },
                            )?;
                            if current.blocked
                                || current.scope != plan.scope
                                || current.files_indexable != plan.files_indexable
                                || current.bytes_indexable != plan.bytes_indexable
                                || current.existing_generation != plan.existing_generation
                            {
                                return Err(Error::InvalidInput(
                                    "admission scope changed since preview; request a new preview"
                                        .into(),
                                ));
                            }
                            let (sender, receiver) = std::sync::mpsc::channel();
                            let selected_socket = socket.clone();
                            let path = plan.scope.to_string_lossy().into_owned();
                            let worker = std::thread::spawn(move || {
                                let result = call(
                                    &selected_socket,
                                    max,
                                    timeout,
                                    RequestType::IndexDelta,
                                    &PathRequest { path },
                                );
                                let _ = sender.send(result);
                            });
                            view.admission = Some(Admission {
                                receiver,
                                worker: Some(worker),
                            });
                            view.message = "Admission request pending; o observes unique job, n explicitly cancels, v resolves terminal standing.".into();
                        } else {
                            view.message = "Admission cancelled.".into();
                        }
                    }
                }
                b's' => {
                    if confirm("Start daemon without indexing?")? {
                        if config.indexing.auto_index {
                            return Err(Error::InvalidInput("TUI start refuses auto_index=true; preview a local compatible config first".into()));
                        }
                        ensure_up(root, &socket, max, timeout, config_source)?;
                        view.observe(root, config);
                        view.message = "Daemon explicitly started; no corpus admitted.".into();
                    }
                }
                b't' => {
                    if confirm("Stop daemon?")? {
                        let _: Value =
                            call(&socket, max, timeout, RequestType::Shutdown, &Empty {})?;
                        view.message = "Stop requested; r refreshes observation.".into();
                    }
                }
                b'l' => {
                    if confirm("Lock off and request stop?")? {
                        service_state::lock(root, "TUI operator lock")?;
                        if socket.exists() {
                            let _: Result<Value> =
                                call(&socket, max, timeout, RequestType::Shutdown, &Empty {});
                        }
                        view.observe(root, config);
                        view.message = "Locked off.".into();
                    }
                }
                b'u' => {
                    if confirm("Remove operator lock-off (does not start daemon)?")? {
                        service_state::unlock(root)?;
                        view.observe(root, config);
                        view.message = "Explicitly unlocked; daemon remains unstarted.".into();
                    }
                }
                _ => (),
            }
            Ok(())
        })();
        if let Err(error) = result {
            action_error = true;
            let (class, message) = adapter::error_parts(&error);
            view.message = format!("{class}: {message}");
            // Never retain results from a different failed query or refused refinement.
            if matches!(pressed, b'/' | b'c' | b'b' | b'x' | b'e') {
                view.rows.clear();
                view.pack = None;
            }
        }
    }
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
