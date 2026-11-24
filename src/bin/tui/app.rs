//! Application state and the reducer. Ports `terminal/mod.rs:322-607` arm by arm; the
//! blocking IPC lives in `ipc.rs`, rendering only ever reads `&App`.
use super::format::{self, safe};
use super::ipc::{self, ErrorKind, UiError};
use lorengine::{
    config::Config,
    service_state::LockState,
    types::{
        ContextPack, ContextSnippet, JobReceipt, JobState, Provenance, QueryOptions,
        SourceReference, StatusInfo, WorkPlan,
    },
};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Instant, SystemTime};

pub const INPUT_LIMIT: usize = 4096;
const PAGE: usize = 10;
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    State,
    Job,
    Plan,
    Results,
    Source,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Input {
    pub text: String,
    /// Character index, not byte index.
    pub cursor: usize,
}

impl Input {
    fn byte(&self, chars: usize) -> usize {
        self.text
            .char_indices()
            .nth(chars)
            .map_or(self.text.len(), |(i, _)| i)
    }
    pub fn len(&self) -> usize {
        self.text.chars().count()
    }
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
    pub fn insert(&mut self, c: char) {
        if c.is_control() || self.len() >= INPUT_LIMIT {
            return;
        }
        let at = self.byte(self.cursor);
        self.text.insert(at, c);
        self.cursor += 1;
    }
    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            let at = self.byte(self.cursor);
            self.text.remove(at);
        }
    }
    pub fn delete(&mut self) {
        if self.cursor < self.len() {
            let at = self.byte(self.cursor);
            self.text.remove(at);
        }
    }
    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }
    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.len());
    }
    pub fn home(&mut self) {
        self.cursor = 0;
    }
    pub fn end(&mut self) {
        self.cursor = self.len();
    }
    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Confirm {
    pub action: ConfirmAction,
    pub title: String,
    pub facts: Vec<String>,
    pub input: Input,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConfirmAction {
    Start,
    Stop,
    LockOff,
    Unlock,
    CancelJob { id: String, operation: String },
    Admit(WorkPlan),
    Quit,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    Normal,
    Search(Input),
    Path(Input),
    Confirm(Box<Confirm>),
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonState {
    Absent,
    IntentionallyOff,
    SocketPresent,
    /// `inspect` itself returned an error.
    Degraded,
}

#[derive(Debug, Clone)]
pub struct Observation {
    pub daemon: DaemonState,
    pub lock: LockState,
    pub corpus: StatusInfo,
    pub endpoint: PathBuf,
    pub protocol_version: u32,
    pub freshness: String,
    pub error: Option<UiError>,
}

#[derive(Debug, Clone)]
pub struct HealthView {
    pub health: lorengine::types::HealthInfo,
    pub status: StatusInfo,
    pub requested_at: SystemTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    All,
    Code,
    Docs,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Scope::All => "all",
            Scope::Code => "code",
            Scope::Docs => "docs",
        }
    }
    fn next(self) -> Self {
        match self {
            Scope::All => Scope::Code,
            Scope::Code => Scope::Docs,
            Scope::Docs => Scope::All,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Authority,
    Anchor,
    Evidence,
    Neighbor,
}

impl RowKind {
    pub fn badge(self) -> &'static str {
        match self {
            RowKind::Authority => "AUTH",
            RowKind::Anchor => "ANCH",
            RowKind::Evidence => "EVID",
            RowKind::Neighbor => "NBR",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Row {
    pub kind: RowKind,
    pub chunk_id: String,
    pub file_path: String,
    pub snippet: ContextSnippet,
    pub score: f32,
    pub provenance: Provenance,
    pub source_reference: Option<SourceReference>,
    pub relation: Option<String>,
    pub is_conversation: bool,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct QueryState {
    pub text: String,
    pub scope: Scope,
    pub options: QueryOptions,
    pub pack: Option<ContextPack>,
    pub rows: Vec<Row>,
    pub selected: usize,
    pub degraded: Option<String>,
}

fn default_options() -> QueryOptions {
    QueryOptions {
        limit: 5,
        ..QueryOptions::default()
    }
}

impl QueryState {
    pub fn new() -> Self {
        Self {
            text: String::new(),
            scope: Scope::All,
            options: default_options(),
            pack: None,
            rows: Vec::new(),
            selected: 0,
            degraded: None,
        }
    }
    fn clear_results(&mut self) {
        self.rows.clear();
        self.pack = None;
        self.selected = 0;
        self.degraded = None;
    }
}

impl Default for QueryState {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug)]
pub struct Admission {
    pub receiver: Receiver<Result<serde_json::Value, UiError>>,
    pub worker: Option<std::thread::JoinHandle<()>>,
    pub started: Instant,
    pub scope: PathBuf,
}

impl Drop for Admission {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chip {
    Ok,
    Pending,
    Off,
    Info,
    Err,
}

impl Chip {
    pub fn glyph(self) -> char {
        match self {
            Chip::Ok => '●',
            Chip::Pending => '◐',
            Chip::Off => '○',
            Chip::Info => '◆',
            Chip::Err => '✕',
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub chip: Chip,
    pub text: String,
}

impl Message {
    pub fn new(chip: Chip, text: impl AsRef<str>) -> Self {
        Self {
            chip,
            text: oneline(text.as_ref()),
        }
    }
}

fn oneline(text: &str) -> String {
    safe(text).replace('\n', " ")
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    ToggleMemory,
    Quit,
    /// Ctrl-C: request exit; the terminal stays open until owned requests are joined.
    QuitNow,
    Help,
    Escape,
    FocusNext,
    FocusPrev,
    FocusPane(Pane),
    Up,
    Down,
    PageUp,
    PageDown,
    Top,
    Bottom,
    Open,
    ToggleDetail,
    Search,
    Scope,
    Boost,
    ExcludeChunk,
    ExcludePath,
    Reset,
    Inspect,
    Health,
    Preview,
    Apply,
    Observe,
    JobStatus,
    Cancel,
    Start,
    Stop,
    LockOff,
    Unlock,
    Redraw,
    InputChar(char),
    InputBackspace,
    InputDelete,
    InputLeft,
    InputRight,
    InputHome,
    InputEnd,
    InputClear,
    InputSubmit,
    InputCancel,
    Noop,
}

pub struct App {
    pub memory_active: bool,
    pub memory: super::memory::View,
    pub root: PathBuf,
    pub config: Config,
    pub config_source: Option<PathBuf>,
    pub version: &'static str,
    pub mode: Mode,
    pub focus: Pane,
    pub observation: Observation,
    pub health: Option<HealthView>,
    pub query: QueryState,
    pub source_scroll: usize,
    /// Largest first row the source renderer allows; written by `ui/source.rs` each frame.
    pub source_max: std::cell::Cell<Option<usize>>,
    pub state_scroll: usize,
    pub plan_scroll: usize,
    pub preview: Option<WorkPlan>,
    pub job: Option<JobReceipt>,
    pub admission: Option<Admission>,
    /// Outcome of the last finished admission request (`● completed · gen …` / `✕ …`), for the job pane.
    pub admission_result: Option<Message>,
    pub message: Message,
    pub summary: Message,
    pub quit_armed: bool,
    pub should_quit: bool,
    pub dirty: bool,
    pub needs_clear: bool,
    pub tick: u32,
}

/// The opening line for an observation (DESIGN.md §9, "open").
pub fn opening_line(observation: &Observation) -> Message {
    match observation.daemon {
        DaemonState::Absent => Message::new(Chip::Off, "opened · daemon absent · nothing started"),
        DaemonState::IntentionallyOff => Message::new(
            Chip::Off,
            format!("opened · locked off · {}", observation.lock.reason),
        ),
        DaemonState::SocketPresent => Message::new(
            Chip::Pending,
            "opened · socket present · health not requested",
        ),
        DaemonState::Degraded => Message::new(
            Chip::Err,
            format!(
                "opened · inspect failed · {}",
                observation
                    .error
                    .as_ref()
                    .map_or("unknown", |e| e.class.as_str())
            ),
        ),
    }
}

/// Message for a failed action, from its classification (DESIGN.md §8, bottom bar).
pub fn error_message(error: &UiError) -> Message {
    match error.kind {
        ErrorKind::DaemonAbsent => Message::new(Chip::Off, "daemon absent · s start"),
        ErrorKind::SocketStale => Message::new(Chip::Err, "stale socket · r inspect · s start"),
        ErrorKind::LockedOff => Message::new(Chip::Err, format!("locked off · {}", error.text)),
        ErrorKind::NotQueryable => Message::new(Chip::Err, "not queryable · a preview"),
        ErrorKind::Busy => Message::new(Chip::Err, "busy · o observe"),
        ErrorKind::EmbeddingFailed => Message::new(Chip::Err, "embedding failed"),
        ErrorKind::Timeout => Message::new(
            Chip::Err,
            "timed out · request may continue in daemon · r inspect · h health",
        ),
        ErrorKind::Invalid => Message::new(Chip::Err, &error.text),
        ErrorKind::Other => Message::new(Chip::Err, format!("{} · {}", error.class, error.text)),
    }
}

/// True when the re-plan differs from the preview the operator confirmed (legacy `mod.rs:539-544`).
pub fn drifted(preview: &WorkPlan, current: &WorkPlan) -> bool {
    current.blocked
        || current.scope != preview.scope
        || current.files_indexable != preview.files_indexable
        || current.bytes_indexable != preview.bytes_indexable
        || current.existing_generation != preview.existing_generation
}

fn state_word(state: JobState) -> String {
    format!("{state:?}").to_uppercase()
}

fn rows_from(pack: &ContextPack) -> Vec<Row> {
    let anchor = |kind, a: &lorengine::types::ContextAnchor| Row {
        kind,
        chunk_id: a.chunk_id.clone(),
        file_path: a.file_path.clone(),
        snippet: a.snippet.clone(),
        score: a.score,
        provenance: a.provenance.clone(),
        source_reference: a.source_reference.clone(),
        relation: None,
        is_conversation: a.is_conversation,
        session_id: a.session_id.clone(),
    };
    let evidence = |kind, e: &lorengine::types::ContextEvidence| Row {
        kind,
        chunk_id: e.chunk_id.clone(),
        file_path: e.file_path.clone(),
        snippet: e.snippet.clone(),
        score: e.score,
        provenance: e.provenance.clone(),
        source_reference: e.source_reference.clone(),
        relation: e.relation_to_anchor.clone(),
        is_conversation: e.is_conversation,
        session_id: e.session_id.clone(),
    };
    let mut rows = Vec::new();
    rows.extend(
        pack.authority_anchors
            .iter()
            .map(|a| anchor(RowKind::Authority, a)),
    );
    rows.extend(
        pack.primary_anchors
            .iter()
            .map(|a| anchor(RowKind::Anchor, a)),
    );
    rows.extend(
        pack.supporting_evidence
            .iter()
            .map(|e| evidence(RowKind::Evidence, e)),
    );
    rows.extend(
        pack.structural_neighbors
            .iter()
            .map(|e| evidence(RowKind::Neighbor, e)),
    );
    rows
}

impl App {
    /// Join TUI-owned remote requests before restoring/closing the terminal.
    pub fn drain_requests(&mut self) {
        self.admission = None;
        self.memory.drain();
    }

    /// Observational: `ipc::inspect` only. No connect, spawn, index, model load or unlock.
    pub fn open(root: &Path, config: &Config, config_source: Option<&Path>) -> App {
        let observation = ipc::inspect(root, config);
        let summary = opening_line(&observation);
        App {
            memory_active: false,
            memory: super::memory::View::default(),
            root: root.to_path_buf(),
            config: config.clone(),
            config_source: config_source.map(Path::to_path_buf),
            version: env!("CARGO_PKG_VERSION"),
            mode: Mode::Normal,
            focus: Pane::Results,
            observation,
            health: None,
            query: QueryState::new(),
            source_scroll: 0,
            source_max: std::cell::Cell::new(None),
            state_scroll: 0,
            plan_scroll: 0,
            preview: None,
            job: None,
            admission: None,
            admission_result: None,
            message: summary.clone(),
            summary,
            quit_armed: false,
            should_quit: false,
            dirty: true,
            needs_clear: false,
            tick: 0,
        }
    }

    pub fn spinner(&self) -> char {
        SPINNER[self.tick as usize % SPINNER.len()]
    }

    /// Results-pane phrase when the table is empty (DESIGN.md §8).
    pub fn results_note(&self) -> String {
        if !self.query.text.trim().is_empty() && self.query.pack.is_some() {
            return "no hits".into();
        }
        match self.observation.daemon {
            DaemonState::Absent => "no query · daemon absent".into(),
            DaemonState::IntentionallyOff => {
                format!(
                    "no query · locked off · {}",
                    safe(&self.observation.lock.reason)
                )
            }
            _ => "no query".into(),
        }
    }

    /// Label for the pre-draw `⠋ <label>` bar when `cmd` is about to block on IPC.
    pub fn blocking_label(&self, cmd: &Command) -> Option<&'static str> {
        let has_query = !self.query.text.trim().is_empty();
        match (&self.mode, cmd) {
            (Mode::Normal, Command::Scope | Command::Reset) if has_query => Some("querying"),
            (Mode::Normal, Command::Boost | Command::ExcludeChunk | Command::ExcludePath)
                if self.query.rows.get(self.query.selected).is_some() =>
            {
                Some("querying")
            }
            (Mode::Normal, Command::Health) => Some("health"),
            (Mode::Normal, Command::Observe | Command::JobStatus) => Some("job"),
            (Mode::Search(_), Command::InputSubmit) => Some("querying"),
            (Mode::Path(_), Command::InputSubmit) => Some("planning"),
            (Mode::Confirm(c), Command::InputSubmit) if c.input.text == "YES" => match c.action {
                ConfirmAction::Start => Some("starting"),
                ConfirmAction::Stop => Some("stopping"),
                ConfirmAction::LockOff => Some("locking"),
                ConfirmAction::Unlock => Some("unlocking"),
                ConfirmAction::CancelJob { .. } => Some("cancelling"),
                ConfirmAction::Admit(_) => Some("planning"),
                ConfirmAction::Quit => None,
            },
            _ => None,
        }
    }

    /// Spinner advance and admission worker poll; never sends IPC.
    pub fn tick(&mut self) {
        let Some(admission) = self.admission.as_ref() else {
            return;
        };
        self.tick = self.tick.wrapping_add(1);
        self.dirty = true;
        let finished = match admission.receiver.try_recv() {
            Ok(result) => Some(Some(result)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(None),
        };
        let Some(outcome) = finished else { return };
        self.admission = None;
        self.quit_armed = false;
        let (result, message) = match outcome {
            Some(Ok(value)) => {
                let generation = value["generation_id"]
                    .as_str()
                    .map_or("none".into(), format::short_id);
                (
                    Message::new(Chip::Ok, format!("completed · gen {generation}")),
                    Message::new(
                        Chip::Ok,
                        format!("admission completed · generation {generation}"),
                    ),
                )
            }
            Some(Err(error)) => (
                Message::new(Chip::Err, &error.class),
                Message::new(
                    Chip::Err,
                    format!("admission {} · {} · v status", error.class, error.text),
                ),
            ),
            None => (
                Message::new(Chip::Err, "no result"),
                Message::new(Chip::Err, "admission worker ended · v status"),
            ),
        };
        self.observation = ipc::inspect(&self.root, &self.config);
        self.summary = opening_line(&self.observation);
        self.admission_result = Some(result);
        self.message = message;
    }

    fn scroll_limit(&self, pane: Pane) -> usize {
        match pane {
            Pane::Source => self.source_max.get().unwrap_or_else(|| {
                self.query
                    .rows
                    .get(self.query.selected)
                    .map_or(0, |r| r.snippet.content.lines().count() + 24)
            }),
            Pane::State => 40,
            Pane::Plan => 24,
            _ => 0,
        }
    }

    pub(crate) fn scroll(&mut self, pane: Pane, by: isize) {
        let limit = self.scroll_limit(pane);
        let slot = match pane {
            Pane::Source => &mut self.source_scroll,
            Pane::State => &mut self.state_scroll,
            Pane::Plan => &mut self.plan_scroll,
            _ => return,
        };
        *slot = (*slot as isize + by).clamp(0, limit as isize) as usize;
    }

    fn move_selection(&mut self, by: isize) {
        let last = self.query.rows.len().saturating_sub(1) as isize;
        let next = (self.query.selected as isize + by).clamp(0, last) as usize;
        if next != self.query.selected {
            self.query.selected = next;
            self.source_scroll = 0;
        }
    }

    fn step(&mut self, by: isize) {
        match self.focus {
            Pane::Results => self.move_selection(by),
            pane => self.scroll(pane, by),
        }
    }

    pub(crate) fn jump(&mut self, bottom: bool) {
        match self.focus {
            Pane::Results => {
                self.query.selected = if bottom {
                    self.query.rows.len().saturating_sub(1)
                } else {
                    0
                };
                self.source_scroll = 0;
            }
            pane => {
                let to = if bottom { self.scroll_limit(pane) } else { 0 };
                match pane {
                    Pane::Source => self.source_scroll = to,
                    Pane::State => self.state_scroll = to,
                    Pane::Plan => self.plan_scroll = to,
                    _ => {}
                }
            }
        }
    }

    fn focus_cycle(&mut self, forward: bool) {
        const ORDER: [Pane; 5] = [
            Pane::Results,
            Pane::Source,
            Pane::State,
            Pane::Job,
            Pane::Plan,
        ];
        let at = ORDER.iter().position(|p| *p == self.focus).unwrap_or(0);
        let next = if forward {
            (at + 1) % ORDER.len()
        } else {
            (at + ORDER.len() - 1) % ORDER.len()
        };
        self.focus = ORDER[next];
    }

    fn set(&mut self, chip: Chip, text: impl AsRef<str>) {
        self.message = Message::new(chip, text);
    }

    fn fail(&mut self, error: &UiError) {
        self.message = error_message(error);
    }

    fn reobserve(&mut self) {
        self.observation = ipc::inspect(&self.root, &self.config);
        self.summary = opening_line(&self.observation);
    }

    fn input_mut(&mut self) -> Option<&mut Input> {
        match &mut self.mode {
            Mode::Search(i) | Mode::Path(i) => Some(i),
            Mode::Confirm(c) => Some(&mut c.input),
            _ => None,
        }
    }

    /// The reducer. Blocking IPC happens inside; every outcome becomes a `Message`.
    pub fn dispatch(&mut self, cmd: Command) {
        if self.memory_active
            && !matches!(
                cmd,
                Command::ToggleMemory | Command::Quit | Command::QuitNow | Command::Redraw
            )
        {
            // Memory owns its read-only key handler; index lifecycle keys never fall through.
            return;
        }
        if cmd == Command::Noop {
            return;
        }
        self.dirty = true;
        if !matches!(cmd, Command::Quit) {
            self.quit_armed = false;
        }
        if !matches!(self.mode, Mode::Normal) && !Self::allowed_in_modal(&cmd) {
            return;
        }
        match cmd {
            Command::ToggleMemory => {
                self.memory_active = !self.memory_active;
                if self.memory_active {
                    self.memory.open(&self.root, self.config_source.as_deref());
                }
            }
            Command::Noop => {}
            Command::QuitNow | Command::Quit => self.should_quit = true,
            Command::Help => self.mode = Mode::Help,
            Command::Escape => {
                if matches!(self.mode, Mode::Normal) {
                    self.message = self.summary.clone();
                } else {
                    self.mode = Mode::Normal;
                }
            }
            Command::Redraw => self.needs_clear = true,
            Command::FocusNext => self.focus_cycle(true),
            Command::FocusPrev => self.focus_cycle(false),
            Command::FocusPane(pane) => self.focus = pane,
            Command::Up => self.step(-1),
            Command::Down => self.step(1),
            Command::PageUp => self.step(-(PAGE as isize)),
            Command::PageDown => self.step(PAGE as isize),
            Command::Top => self.jump(false),
            Command::Bottom => self.jump(true),
            Command::Open => {
                if self.query.rows.is_empty() {
                    self.set(Chip::Off, "no hit · / search");
                } else {
                    self.focus = Pane::Source;
                    self.source_scroll = 0;
                }
            }
            Command::ToggleDetail => {
                self.focus = if self.focus == Pane::Results {
                    Pane::Source
                } else {
                    Pane::Results
                };
            }
            Command::Search => self.mode = Mode::Search(Input::default()),
            Command::Scope => {
                self.query.scope = self.query.scope.next();
                if self.query.text.trim().is_empty() {
                    self.set(Chip::Info, format!("scope {}", self.query.scope.label()));
                } else {
                    self.run_query(false);
                }
            }
            Command::Boost | Command::ExcludeChunk | Command::ExcludePath => self.refine(&cmd),
            Command::Reset => {
                self.query.options = default_options();
                self.set(Chip::Info, "refinements cleared");
                if !self.query.text.trim().is_empty() {
                    self.run_query(false);
                }
            }
            Command::Inspect => {
                self.reobserve();
                if self.observation.daemon == DaemonState::Degraded {
                    let class = self
                        .observation
                        .error
                        .as_ref()
                        .map_or("unknown", |e| e.class.as_str());
                    self.message = Message::new(Chip::Err, format!("inspect failed · {class}"));
                } else {
                    self.set(Chip::Info, "disk re-read · freshness unknown");
                }
            }
            Command::Health => match ipc::health_status(&self.root, &self.config) {
                Ok((health, status)) => {
                    self.set(
                        Chip::Ok,
                        format!("health · running · {}", health.daemon_identity),
                    );
                    self.health = Some(HealthView {
                        health,
                        status,
                        requested_at: SystemTime::now(),
                    });
                    self.state_scroll = 0;
                }
                Err(error) => self.fail(&error),
            },
            Command::Preview => {
                if self.admission.is_some() {
                    self.set(
                        Chip::Err,
                        "admission request pending · o observe · v status",
                    );
                } else {
                    self.mode = Mode::Path(Input::default());
                }
            }
            Command::Apply => self.begin_apply(),
            Command::Observe => match ipc::active_job(&self.root, &self.config) {
                Ok(Some(job)) => {
                    self.set(
                        Chip::Ok,
                        format!(
                            "job observed · {} · {} · {}",
                            format::short_id(&job.job_id),
                            job.operation,
                            state_word(job.state)
                        ),
                    );
                    self.job = Some(job);
                }
                Ok(None) => self.set(Chip::Off, "no active job · not a terminal receipt"),
                Err(error) => self.fail(&error),
            },
            Command::JobStatus => self.job_status(),
            Command::Cancel => self.begin_cancel(),
            Command::Start => self.open_confirm(
                ConfirmAction::Start,
                "start daemon",
                vec!["daemon only · no corpus admitted".into()],
            ),
            Command::Stop => self.open_confirm(
                ConfirmAction::Stop,
                "stop daemon",
                vec!["shutdown request to the daemon".into()],
            ),
            Command::LockOff => self.open_confirm(
                ConfirmAction::LockOff,
                "lock off",
                vec!["writes the lock · requests daemon stop".into()],
            ),
            Command::Unlock => self.open_confirm(
                ConfirmAction::Unlock,
                "unlock",
                vec!["removes the lock · daemon stays unstarted".into()],
            ),
            Command::InputChar(c) => {
                if let Some(input) = self.input_mut() {
                    input.insert(c);
                }
            }
            Command::InputBackspace => self.edit(Input::backspace),
            Command::InputDelete => self.edit(Input::delete),
            Command::InputLeft => self.edit(Input::left),
            Command::InputRight => self.edit(Input::right),
            Command::InputHome => self.edit(Input::home),
            Command::InputEnd => self.edit(Input::end),
            Command::InputClear => self.edit(Input::clear),
            Command::InputSubmit => self.submit(),
            Command::InputCancel => self.cancel_input(),
        }
    }

    fn allowed_in_modal(cmd: &Command) -> bool {
        matches!(
            cmd,
            Command::Escape
                | Command::QuitNow
                | Command::Redraw
                | Command::InputChar(_)
                | Command::InputBackspace
                | Command::InputDelete
                | Command::InputLeft
                | Command::InputRight
                | Command::InputHome
                | Command::InputEnd
                | Command::InputClear
                | Command::InputSubmit
                | Command::InputCancel
        )
    }

    fn edit(&mut self, f: fn(&mut Input)) {
        if let Some(input) = self.input_mut() {
            f(input);
        }
    }

    fn open_confirm(&mut self, action: ConfirmAction, title: &str, facts: Vec<String>) {
        self.mode = Mode::Confirm(Box::new(Confirm {
            action,
            title: title.into(),
            facts,
            input: Input::default(),
        }));
    }

    fn cancel_input(&mut self) {
        let previous = std::mem::replace(&mut self.mode, Mode::Normal);
        if let Mode::Confirm(c) = previous {
            self.declined(&c.action);
        }
    }

    fn declined(&mut self, action: &ConfirmAction) {
        match action {
            ConfirmAction::Start => self.set(Chip::Off, "start declined"),
            ConfirmAction::Stop => self.set(Chip::Off, "stop declined · nothing sent"),
            ConfirmAction::LockOff => self.set(Chip::Off, "lock off declined · nothing sent"),
            ConfirmAction::Unlock => self.set(Chip::Off, "unlock declined · nothing sent"),
            ConfirmAction::CancelJob { .. } => {
                self.set(Chip::Off, "cancel declined · nothing sent")
            }
            ConfirmAction::Admit(_) => {
                self.preview = None;
                self.set(Chip::Off, "admission declined · nothing sent");
            }
            ConfirmAction::Quit => self.set(Chip::Off, "quit declined"),
        }
    }

    fn submit(&mut self) {
        let previous = std::mem::replace(&mut self.mode, Mode::Normal);
        match previous {
            Mode::Search(input) => {
                self.query.text = input.text;
                self.focus = Pane::Results;
                self.run_query(false);
            }
            Mode::Path(input) => self.run_preview(input.text.trim()),
            Mode::Confirm(c) => {
                if c.input.text == "YES" {
                    self.confirmed(c.action);
                } else {
                    self.declined(&c.action);
                }
            }
            other => self.mode = other,
        }
    }

    /// Query or refine with the retained options; any failure clears rows and pack.
    fn run_query(&mut self, refine: bool) {
        self.query.options.code_only = self.query.scope == Scope::Code;
        self.query.options.docs_only = self.query.scope == Scope::Docs;
        let text = self.query.text.clone();
        match ipc::query(&self.root, &self.config, &text, &self.query.options, refine) {
            Ok(pack) => {
                let rows = rows_from(&pack);
                let degraded = ipc::degraded(&pack);
                let hits = if rows.len() == 1 { "hit" } else { "hits" };
                self.message = if let Some(notice) = &degraded {
                    Message::new(Chip::Pending, format!("{} {hits} · {notice}", rows.len()))
                } else if rows.is_empty() {
                    Message::new(Chip::Off, format!("no hits · \"{}\"", text.trim()))
                } else {
                    Message::new(
                        Chip::Ok,
                        format!(
                            "{} {hits} · {} / {} tokens · {} → {} candidates",
                            rows.len(),
                            format::count(pack.total_tokens_used.into()),
                            format::count(pack.token_budget.into()),
                            format::count(pack.candidates_considered.into()),
                            format::count(pack.candidates_included.into()),
                        ),
                    )
                };
                self.query.rows = rows;
                self.query.selected = 0;
                self.query.degraded = degraded;
                self.query.pack = Some(pack);
                self.source_scroll = 0;
            }
            Err(error) => {
                self.query.clear_results();
                self.fail(&error);
            }
        }
    }

    fn refine(&mut self, cmd: &Command) {
        let Some(row) = self.query.rows.get(self.query.selected) else {
            self.set(Chip::Off, "no selection · / search");
            return;
        };
        let (chunk, path) = (row.chunk_id.clone(), row.file_path.clone());
        let (list, value) = match cmd {
            Command::ExcludeChunk => (&mut self.query.options.exclude_chunk_ids, chunk),
            Command::Boost => (&mut self.query.options.boost_paths, path),
            _ => (&mut self.query.options.exclude_paths, path),
        };
        if !list.contains(&value) {
            list.push(value);
        }
        self.run_query(true);
    }

    fn run_preview(&mut self, path: &str) {
        self.preview = None;
        self.query.clear_results();
        self.query.text.clear();
        match ipc::plan(&self.root, &self.config, path) {
            Ok(plan) => {
                self.message = if plan.blocked {
                    Message::new(
                        Chip::Err,
                        format!(
                            "preview blocked · {}",
                            plan.reasons.first().map_or("blocked", String::as_str)
                        ),
                    )
                } else {
                    Message::new(
                        Chip::Info,
                        format!(
                            "preview · {} · {} files · {}",
                            format::rel_path(&plan.scope, &self.root),
                            format::count(plan.files_indexable),
                            format::bytes(plan.bytes_indexable)
                        ),
                    )
                };
                self.preview = Some(plan);
                self.plan_scroll = 0;
                self.focus = Pane::Plan;
            }
            Err(error) => self.fail(&error),
        }
    }

    fn begin_apply(&mut self) {
        if self.admission.is_some() {
            self.set(
                Chip::Err,
                "admission request pending · o observe · v status",
            );
            return;
        }
        let Some(plan) = self.preview.clone() else {
            self.set(Chip::Err, "no preview · a first");
            return;
        };
        if plan.blocked {
            self.preview = None;
            let reason = plan.reasons.first().map_or("blocked", String::as_str);
            self.set(Chip::Err, format!("preview blocked · {reason}"));
            return;
        }
        let facts = vec![
            format!(
                "{} files · {} · existing generation {}",
                format::count(plan.files_indexable),
                format::bytes(plan.bytes_indexable),
                plan.existing_generation
                    .as_deref()
                    .map_or("none".into(), format::short_id)
            ),
            "index_delta on the daemon · a new generation is published on success".into(),
        ];
        let title = format!("admit {}", format::rel_path(&plan.scope, &self.root));
        self.open_confirm(ConfirmAction::Admit(plan), &title, facts);
    }

    fn job_status(&mut self) {
        let Some(id) = self.job.as_ref().map(|j| j.job_id.clone()) else {
            self.set(Chip::Err, "no observed job · o first");
            return;
        };
        match ipc::job_status(&self.root, &self.config, &id) {
            Ok(receipt) => {
                self.message = match receipt.state {
                    JobState::Running => Message::new(Chip::Ok, "RUNNING · not terminal"),
                    JobState::Completed => Message::new(
                        Chip::Ok,
                        format!(
                            "COMPLETED · generation {}",
                            receipt
                                .generation_id
                                .as_deref()
                                .map_or("none".into(), format::short_id)
                        ),
                    ),
                    JobState::Cancelled => {
                        Message::new(Chip::Err, "CANCELLED · at engine checkpoint")
                    }
                    JobState::Interrupted => {
                        Message::new(Chip::Err, "INTERRUPTED · no outcome inferred")
                    }
                    other => Message::new(
                        Chip::Pending,
                        format!("{} · not terminal", state_word(other)),
                    ),
                };
                self.job = Some(receipt);
            }
            Err(error) => self.fail(&error),
        }
    }

    fn begin_cancel(&mut self) {
        let Some(job) = self.job.clone() else {
            self.set(Chip::Err, "no observed job · o first");
            return;
        };
        if job.state != JobState::Running {
            self.set(Chip::Err, "job is terminal · nothing sent");
            return;
        }
        let facts = vec![format!(
            "{} · {}",
            format::short_id(&job.job_id),
            job.operation
        )];
        let title = format!("cancel job {}", format::short_id(&job.job_id));
        self.open_confirm(
            ConfirmAction::CancelJob {
                id: job.job_id,
                operation: job.operation,
            },
            &title,
            facts,
        );
    }

    /// Run a confirmed action; lifecycle actions may print to stdout, so they set `needs_clear`.
    fn confirmed(&mut self, action: ConfirmAction) {
        match action {
            ConfirmAction::Quit => self.should_quit = true,
            ConfirmAction::Start => {
                let result = ipc::start(&self.root, &self.config, self.config_source.as_deref());
                self.needs_clear = true;
                match result {
                    Ok(()) => {
                        self.reobserve();
                        self.set(Chip::Ok, "started · no corpus admitted");
                    }
                    Err(error) if error.kind == ErrorKind::LockedOff => self.fail(&error),
                    Err(error) if error.text == "auto_index = true" => {
                        self.set(Chip::Err, "start refused · auto_index = true");
                    }
                    Err(error) => self.set(Chip::Err, format!("start failed · {}", error.text)),
                }
            }
            ConfirmAction::Stop => {
                let result = ipc::stop(&self.root, &self.config);
                self.needs_clear = true;
                match result {
                    Ok(()) => self.set(Chip::Info, "stop requested · r inspect"),
                    Err(error) => self.fail(&error),
                }
            }
            ConfirmAction::LockOff => {
                let result = ipc::lock_off(&self.root, &self.config);
                self.needs_clear = true;
                match result {
                    Ok(()) => {
                        self.reobserve();
                        self.set(Chip::Ok, "locked off · stop requested");
                    }
                    Err(error) => self.fail(&error),
                }
            }
            ConfirmAction::Unlock => {
                let result = ipc::unlock(&self.root);
                self.needs_clear = true;
                match result {
                    Ok(()) => {
                        self.reobserve();
                        self.set(Chip::Ok, "unlocked · daemon not started");
                    }
                    Err(error) => self.fail(&error),
                }
            }
            ConfirmAction::CancelJob { id, .. } => match ipc::cancel(&self.root, &self.config, &id)
            {
                Ok(receipt) => {
                    self.job = Some(receipt);
                    self.set(Chip::Pending, "cancel requested · pending, not terminal");
                }
                Err(error) => self.fail(&error),
            },
            ConfirmAction::Admit(plan) => {
                // The preview is consumed whatever happens next.
                self.preview = None;
                let scope = plan.scope.to_string_lossy().into_owned();
                match ipc::plan(&self.root, &self.config, &scope) {
                    Ok(current) if drifted(&plan, &current) => {
                        self.set(Chip::Err, "scope changed since preview · a again");
                    }
                    Ok(_) => {
                        let (receiver, worker) =
                            ipc::spawn_index_delta(&self.root, &self.config, &scope);
                        self.admission = Some(Admission {
                            receiver,
                            worker: Some(worker),
                            started: Instant::now(),
                            scope: plan.scope,
                        });
                        self.admission_result = None;
                        self.set(Chip::Pending, "admission requested · o observe · v status");
                    }
                    Err(error) => self.fail(&error),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn app(dir: &Path) -> App {
        App::open(dir, &Config::default(), None)
    }
    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.dispatch(Command::InputChar(c));
        }
    }
    fn plan(files: u64, bytes: u64) -> WorkPlan {
        WorkPlan {
            operation: "index".into(),
            scope: PathBuf::from("/p/docs"),
            files_considered: files,
            files_indexable: files,
            files_skipped: 0,
            bytes_indexable: bytes,
            embed_chunks: 0,
            sample_chunks: 0,
            sample_chunks_per_second: 0,
            estimate_threads: 2,
            estimated_milliseconds: 0,
            existing_generation: Some("g1".into()),
            will_write: true,
            blocked: false,
            reasons: vec![],
        }
    }

    #[test]
    fn open_is_observational_and_reports_absent() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path());
        assert_eq!(app.observation.daemon, DaemonState::Absent);
        assert_eq!(
            app.message,
            Message::new(Chip::Off, "opened · daemon absent · nothing started")
        );
        assert_eq!(app.focus, Pane::Results);
        assert!(app.health.is_none() && app.admission.is_none());
        assert!(!dir.path().join(".lorengine/lorengd.sock").exists());
        assert_eq!(app.results_note(), "no query · daemon absent");
    }

    #[test]
    fn mode_transitions_search_path_help() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        app.dispatch(Command::Search);
        assert!(matches!(app.mode, Mode::Search(_)));
        type_text(&mut app, "héllo");
        app.dispatch(Command::InputBackspace);
        match &app.mode {
            Mode::Search(i) => assert_eq!((i.text.as_str(), i.cursor), ("héll", 4)),
            _ => panic!("not searching"),
        }
        app.dispatch(Command::InputCancel);
        assert_eq!(app.mode, Mode::Normal);
        app.dispatch(Command::Preview);
        assert!(matches!(app.mode, Mode::Path(_)));
        app.dispatch(Command::Escape);
        assert_eq!(app.mode, Mode::Normal);
        app.dispatch(Command::Help);
        assert_eq!(app.mode, Mode::Help);
        app.dispatch(Command::Escape);
        assert_eq!(app.mode, Mode::Normal);
        assert!(!app.should_quit, "escape never quits");
    }

    #[test]
    fn input_edits_by_character_and_caps_at_the_limit() {
        let mut input = Input::default();
        for c in "aéz".chars() {
            input.insert(c);
        }
        input.left();
        input.left();
        input.insert('X');
        assert_eq!(input.text, "aXéz");
        input.delete();
        assert_eq!(input.text, "aXz");
        input.home();
        input.delete();
        assert_eq!((input.text.as_str(), input.cursor), ("Xz", 0));
        input.end();
        assert_eq!(input.cursor, 2);
        input.clear();
        for _ in 0..INPUT_LIMIT + 10 {
            input.insert('a');
        }
        assert_eq!(input.len(), INPUT_LIMIT);
        input.insert('\x1b');
        assert_eq!(input.len(), INPUT_LIMIT);
    }

    #[test]
    fn confirm_accepts_only_exact_yes() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        for wrong in ["yes", "YES ", "Y", ""] {
            app.dispatch(Command::Stop);
            assert!(matches!(app.mode, Mode::Confirm(_)));
            type_text(&mut app, wrong);
            assert_eq!(app.blocking_label(&Command::InputSubmit), None);
            app.dispatch(Command::InputSubmit);
            assert_eq!(app.mode, Mode::Normal);
            assert_eq!(
                app.message,
                Message::new(Chip::Off, "stop declined · nothing sent"),
                "{wrong:?}"
            );
        }
        app.dispatch(Command::Unlock);
        app.dispatch(Command::InputCancel);
        assert_eq!(app.message.text, "unlock declined · nothing sent");
    }

    #[test]
    fn yes_unlock_runs_and_does_not_start_a_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        app.dispatch(Command::Unlock);
        type_text(&mut app, "YES");
        assert_eq!(app.blocking_label(&Command::InputSubmit), Some("unlocking"));
        app.dispatch(Command::InputSubmit);
        assert_eq!(
            app.message,
            Message::new(Chip::Ok, "unlocked · daemon not started")
        );
        assert!(app.needs_clear);
        assert_eq!(app.observation.daemon, DaemonState::Absent);
    }

    #[test]
    fn start_refuses_auto_index_after_yes() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.indexing.auto_index = true;
        let mut app = App::open(dir.path(), &config, None);
        app.dispatch(Command::Start);
        type_text(&mut app, "YES");
        app.dispatch(Command::InputSubmit);
        assert_eq!(
            app.message,
            Message::new(Chip::Err, "start refused · auto_index = true")
        );
        assert!(app.needs_clear);
    }

    #[test]
    fn quit_requests_exit_and_joins_owned_worker_before_drop_finishes() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        for command in [Command::Quit, Command::QuitNow] {
            let dir = tempfile::tempdir().unwrap();
            let mut app = app(dir.path());
            let finished = Arc::new(AtomicBool::new(false));
            let done = finished.clone();
            let (sender, receiver) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                done.store(true, Ordering::SeqCst);
                let _ = sender.send(Ok(serde_json::json!({})));
            });
            app.admission = Some(Admission {
                receiver,
                worker: Some(worker),
                started: Instant::now(),
                scope: dir.path().into(),
            });
            app.dispatch(command);
            assert!(app.should_quit);
            app.drain_requests();
            assert!(finished.load(Ordering::SeqCst));
            assert!(app.admission.is_none());
        }
    }

    #[test]
    fn scope_cycles_without_a_query_and_does_no_ipc() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        app.dispatch(Command::Scope);
        assert_eq!(
            (app.query.scope, app.message.clone()),
            (Scope::Code, Message::new(Chip::Info, "scope code"))
        );
        assert_eq!(app.blocking_label(&Command::Scope), None);
        app.dispatch(Command::Scope);
        app.dispatch(Command::Scope);
        assert_eq!(app.query.scope, Scope::All);
        assert_eq!(app.message.text, "scope all");
    }

    #[test]
    fn apply_without_preview_and_blocked_preview() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        app.dispatch(Command::Apply);
        assert_eq!(app.message, Message::new(Chip::Err, "no preview · a first"));
        assert_eq!(app.mode, Mode::Normal);
        let mut blocked = plan(3, 10);
        blocked.blocked = true;
        blocked.reasons = vec!["outside project".into()];
        app.preview = Some(blocked);
        app.dispatch(Command::Apply);
        assert_eq!(app.message.text, "preview blocked · outside project");
        assert!(app.preview.is_none(), "the preview is consumed");
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn apply_opens_the_modal_keeps_the_preview_visible_then_consumes_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        app.preview = Some(plan(7, 42_189));
        app.dispatch(Command::Apply);
        match &app.mode {
            Mode::Confirm(c) => {
                assert_eq!(c.title, "admit /p/docs");
                assert!(c.facts[0].contains("7 files") && c.facts[0].contains("41.2 KiB"));
            }
            other => panic!("{other:?}"),
        }
        assert!(app.preview.is_some());
        app.dispatch(Command::InputCancel);
        assert!(app.preview.is_none());
        assert_eq!(
            app.message,
            Message::new(Chip::Off, "admission declined · nothing sent")
        );
    }

    #[test]
    fn drift_refusal_logic() {
        let base = plan(7, 100);
        assert!(!drifted(&base, &base.clone()));
        let mut other = base.clone();
        other.files_indexable = 8;
        assert!(drifted(&base, &other));
        let mut other = base.clone();
        other.bytes_indexable = 101;
        assert!(drifted(&base, &other));
        let mut other = base.clone();
        other.existing_generation = Some("g2".into());
        assert!(drifted(&base, &other));
        let mut other = base.clone();
        other.scope = PathBuf::from("/p/other");
        assert!(drifted(&base, &other));
        let mut other = base.clone();
        other.blocked = true;
        assert!(drifted(&base, &other));
    }

    #[test]
    fn tick_completes_an_admission_without_ipc() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        let (sender, receiver) = mpsc::channel();
        app.admission = Some(Admission {
            receiver,
            worker: None,
            started: Instant::now(),
            scope: PathBuf::from("/p"),
        });
        app.tick();
        assert!(app.admission.is_some());
        sender
            .send(Ok(serde_json::json!({"generation_id": "9f3c21ab7e0d4c5a"})))
            .unwrap();
        app.tick();
        assert!(app.admission.is_none());
        assert_eq!(
            app.message,
            Message::new(Chip::Ok, "admission completed · generation 9f3c21ab")
        );
        assert_eq!(
            app.admission_result,
            Some(Message::new(Chip::Ok, "completed · gen 9f3c21ab"))
        );
    }

    #[test]
    fn tick_reports_a_vanished_worker_and_a_failed_request() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        let (sender, receiver) = mpsc::channel::<Result<serde_json::Value, UiError>>();
        drop(sender);
        app.admission = Some(Admission {
            receiver,
            worker: None,
            started: Instant::now(),
            scope: PathBuf::from("/p"),
        });
        app.tick();
        assert_eq!(
            app.message,
            Message::new(Chip::Err, "admission worker ended · v status")
        );
        let (sender, receiver) = mpsc::channel();
        app.admission = Some(Admission {
            receiver,
            worker: None,
            started: Instant::now(),
            scope: PathBuf::from("/p"),
        });
        sender
            .send(Err(UiError {
                class: "mutation_busy".into(),
                text: "busy".into(),
                kind: ErrorKind::Busy,
            }))
            .unwrap();
        app.tick();
        assert_eq!(
            app.message.text,
            "admission mutation_busy · busy · v status"
        );
    }

    #[test]
    fn focus_cycles_in_reading_order_and_digits_jump() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        let mut seen = vec![app.focus];
        for _ in 0..5 {
            app.dispatch(Command::FocusNext);
            seen.push(app.focus);
        }
        assert_eq!(
            seen,
            vec![
                Pane::Results,
                Pane::Source,
                Pane::State,
                Pane::Job,
                Pane::Plan,
                Pane::Results
            ]
        );
        app.dispatch(Command::FocusPrev);
        assert_eq!(app.focus, Pane::Plan);
        app.dispatch(Command::FocusPane(Pane::State));
        assert_eq!(app.focus, Pane::State);
        app.dispatch(Command::ToggleDetail);
        assert_eq!(app.focus, Pane::Results);
    }

    #[test]
    fn query_failure_clears_results_and_names_the_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        app.dispatch(Command::Search);
        type_text(&mut app, "where is the socket");
        app.dispatch(Command::InputSubmit);
        assert_eq!(
            app.message,
            Message::new(Chip::Off, "daemon absent · s start")
        );
        assert!(app.query.rows.is_empty() && app.query.pack.is_none());
        assert_eq!(app.query.text, "where is the socket");
        app.dispatch(Command::Search);
        app.dispatch(Command::InputSubmit);
        assert_eq!(app.message.text, "query is required and must be non-empty");
    }

    #[test]
    fn locked_root_refuses_queries_with_the_reason() {
        let dir = tempfile::tempdir().unwrap();
        lorengine::service_state::lock(dir.path(), "maintenance").unwrap();
        let mut app = app(dir.path());
        assert_eq!(
            app.message,
            Message::new(Chip::Off, "opened · locked off · maintenance")
        );
        app.dispatch(Command::Search);
        type_text(&mut app, "x");
        app.dispatch(Command::InputSubmit);
        assert_eq!(
            app.message,
            Message::new(Chip::Err, "locked off · maintenance")
        );
        assert_eq!(app.results_note(), "no query · locked off · maintenance");
    }
}
