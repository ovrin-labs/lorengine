//! Store-picker state and rendering in the accepted index frame.
use super::super::{
    app::{App, Command, Input, Mode, Pane},
    format,
    theme::Theme,
    ui::{self, widgets},
};
use super::{
    answers,
    filters::{self, Filters},
    reader::Pending,
    session::Session,
    source,
};
use lorengine::query_stores::{
    ask::{Answer, AskRequest, Interpretation},
    StoreKind, StoreStatus,
};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
    Frame,
};
use std::cell::Cell;

pub struct View {
    /// Displayed as returned by the shared caller core; no authority inference in the renderer.
    pub caller_label: String,
    pub session: Option<Session>,
    pub open_context: Option<(std::path::PathBuf, Option<std::path::PathBuf>)>,
    pub selection_explicit: bool,
    pub filters: Filters,
    pub filter_draft: Option<filters::Draft>,
    pub candidates: Option<super::candidates::State>,
    pub health_detail: bool,
    pub help: bool,
    pub help_scroll: Cell<usize>,
    pub help_max: Cell<usize>,
    pub health_scroll: Cell<usize>,
    pub health_max: Cell<usize>,
    pub input: Option<Input>,
    pub question: String,
    pub answer: Option<Answer>,
    pub answer_previous: bool,
    pub notice: Option<super::notice::Notice>,
    pub read_interpretation: Option<Interpretation>,
    pub selected: usize,
    pub source: Option<lorengine::query_stores::SourceProjection>,
    pub source_failed: bool,
    pub source_scroll: Cell<usize>,
    pub source_max: Cell<usize>,
    pub source_column: usize,
    pub source_column_max: Cell<usize>,
    pub answer_scroll: Cell<usize>,
    pub answer_max: Cell<usize>,
    pub last_selected: Cell<Option<usize>>,
    pub answer_viewport: Cell<(u16, u16)>,
    pub pending: Option<Pending<Answer>>,
    pub request: Option<AskRequest>,
    pub stores: Vec<StoreStatus>,
    pub checked: Vec<StoreKind>,
    pub cursor: usize,
    pub focus: Pane,
    pub exact_column: usize,
    pub message: String,
    /// The last hand-off file saved from the answer on screen.
    pub saved: Option<std::path::PathBuf>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            caller_label: "Unknown · working".into(),
            session: None,
            open_context: None,
            selection_explicit: false,
            filters: Filters::default(),
            filter_draft: None,
            candidates: None,
            health_detail: false,
            help: false,
            help_scroll: Cell::new(0),
            help_max: Cell::new(0),
            health_scroll: Cell::new(0),
            health_max: Cell::new(0),
            input: None,
            question: String::new(),
            answer: None,
            answer_previous: false,
            notice: None,
            read_interpretation: None,
            selected: 0,
            source: None,
            source_failed: false,
            source_scroll: Cell::new(0),
            source_max: Cell::new(0),
            source_column: 0,
            source_column_max: Cell::new(0),
            answer_scroll: Cell::new(0),
            answer_max: Cell::new(0),
            last_selected: Cell::new(None),
            answer_viewport: Cell::new((0, 0)),
            pending: None,
            request: None,
            stores: Vec::new(),
            checked: Vec::new(),
            cursor: 0,
            focus: Pane::State,
            exact_column: 0,
            message: "Ready".into(),
            saved: None,
        }
    }
}

impl View {
    pub fn open(&mut self, root: &std::path::Path, config_source: Option<&std::path::Path>) {
        self.open_context = Some((
            root.to_path_buf(),
            config_source.map(std::path::Path::to_path_buf),
        ));
        if self.session.is_none() {
            match Session::open(root, config_source) {
                Ok(session) => {
                    self.caller_label = session.caller_label();
                    self.checked = session.default_stores();
                    self.session = Some(session);
                    self.refresh_health();
                }
                Err(_) => {
                    self.notice = Some(super::notice::Notice::Unavailable);
                    self.answer_previous = self.answer.is_some();
                    self.message = "Store unavailable".into();
                }
            }
        } else {
            self.reauthorize();
        }
    }
    fn reauthorize(&mut self) {
        if let Some(session) = self.session.as_mut() {
            if session.refresh_caller() {
                self.pending = None;
                self.candidates = None;
                self.answer = None;
                self.answer_previous = false;
                self.source = None;
                self.request = None;
                self.read_interpretation = None;
                self.question.clear();
                self.input = None;
                self.filter_draft = None;
                self.filters = Filters::default();
                self.stores = session.status().unwrap_or_default();
                self.notice = Some(super::notice::Notice::PrivateUnavailable);
                self.checked = session.default_stores();
                self.selection_explicit = false;
                self.message = "Private sources unavailable in this session".into();
            }
            self.caller_label = session.caller_label();
        }
    }
    fn refresh_health(&mut self) {
        if self.session.is_none() {
            if let Some((root, config)) = self.open_context.clone() {
                self.open(&root, config.as_deref());
            }
            return;
        }
        self.reauthorize();
        if let Some(session) = &self.session {
            match session.status() {
                Ok(stores) => {
                    self.stores = stores;
                    self.cursor = self.cursor.min(self.stores.len().saturating_sub(1));
                    if self.request.is_none() && self.question.is_empty() {
                        self.notice = None;
                        self.message = "Ready".into();
                    }
                }
                Err(_) => {
                    self.stores.clear();
                    self.notice = Some(super::notice::Notice::Unavailable);
                    self.answer_previous = self.answer.is_some();
                    self.message = "Store unavailable".into();
                }
            }
        }
    }

    pub fn editing_text(&self) -> bool {
        self.input.is_some()
            || self.filter_draft.is_some()
            || self.candidates.as_ref().is_some_and(|c| c.input.is_some())
    }
    pub fn has_modal(&self) -> bool {
        self.editing_text() || self.health_detail || self.help
    }
    fn rerun_question(&mut self) {
        if self.question.trim().is_empty() {
            return;
        }
        let request = self.request.clone().unwrap_or_else(|| AskRequest {
            question: self.question.clone(),
            limit: 20,
            ..Default::default()
        });
        self.start_request(request);
    }
    pub fn begin_ask(&mut self) {
        let mut input = Input::default();
        for c in self.question.chars() {
            input.insert(c);
        }
        self.input = Some(input);
    }
    fn submit(&mut self) {
        let Some(input) = self.input.take() else {
            return;
        };
        if input.text.trim().is_empty() {
            return;
        }
        self.start_request(AskRequest {
            question: input.text,
            limit: 20,
            ..Default::default()
        });
    }
    fn start_request(&mut self, mut request: AskRequest) {
        self.reauthorize();
        let Some(session) = self.session.clone() else {
            self.filters.apply(&mut request);
            self.question = request.question.clone();
            self.request = Some(request);
            self.notice = Some(super::notice::Notice::Unavailable);
            self.message = "Store unavailable".into();
            return;
        };
        request.stores = if self.selection_explicit {
            self.checked.clone()
        } else {
            Vec::new()
        };
        self.filters.apply(&mut request);
        self.question = request.question.clone();
        self.request = Some(request.clone());
        self.saved = None;
        self.answer_previous = self.answer.is_some();
        self.notice = None;
        self.read_interpretation = None;
        self.message = "Reading stores…".into();
        self.pending = None;
        self.pending = Some(Pending::start(move || session.ask(&request)));
        self.focus = Pane::Results;
    }
    pub fn poll(&mut self) -> bool {
        if self.candidates.as_mut().is_some_and(|c| c.poll()) {
            self.reauthorize();
            return true;
        }
        let Some(pending) = self.pending.as_mut() else {
            return false;
        };
        let Some(result) = pending.poll() else {
            return false;
        };
        self.pending = None;
        let allowed_before = self.session.as_ref().is_some_and(|s| s.side.allowed);
        self.reauthorize();
        if allowed_before && self.session.as_ref().is_some_and(|s| !s.side.allowed) {
            return true;
        }
        match result {
            Ok(answer) => {
                let metadata = self.session.as_ref().and_then(|s| s.status().ok());
                self.notice = self.session.as_ref().and_then(|s| {
                    super::notice::Notice::answer(&answer, metadata.as_deref(), &s.side)
                });
                self.stores = metadata.unwrap_or_default();
                self.read_interpretation = Some(answer.interpretation.clone());
                self.message = self.notice.map_or("Ready", |n| n.title()).into();
                if answer.hits.is_empty()
                    && self.answer.is_some()
                    && matches!(
                        self.notice,
                        Some(super::notice::Notice::NotBuilt | super::notice::Notice::Unavailable)
                    )
                {
                    self.answer_previous = true;
                    self.answer_scroll.set(0);
                    self.last_selected.set(None);
                    return true;
                }
                self.answer = Some(answer);
                self.answer_previous = false;
                self.selected = 0;
                self.source = None;
                self.source_failed = false;
                self.answer_scroll.set(0);
                self.last_selected.set(None);
            }
            Err(error) => {
                let notice = super::notice::Notice::error(&error);
                self.notice = Some(notice);
                self.message = notice.title().into();
                self.read_interpretation = None;
                self.stores = self
                    .session
                    .as_ref()
                    .and_then(|s| s.status().ok())
                    .unwrap_or_default();
                self.answer_previous = self.answer.is_some();
                self.answer_scroll.set(0);
                self.last_selected.set(None);
            }
        }
        true
    }
    pub fn drain(&mut self) {
        self.pending = None;
        if let Some(candidates) = &mut self.candidates {
            candidates.pending = None;
        }
    }
    pub fn open_selected_source(&mut self) {
        self.reauthorize();
        let Some(hit) = self
            .answer
            .as_ref()
            .and_then(|answer| answer.hits.get(self.selected))
        else {
            return;
        };
        let Some(session) = &self.session else {
            return;
        };
        match session.open_source(hit) {
            Ok(source) => {
                self.source = Some(source);
                self.source_failed = false;
                self.source_scroll.set(0);
                self.source_column = 0;
                self.focus = Pane::Source;
            }
            Err(_) => {
                self.source = None;
                self.source_failed = true;
                self.source_scroll.set(0);
                self.focus = Pane::Source;
                self.message = "Source unavailable".into();
            }
        }
    }
    /// One step to hand the answer on screen to an agent: one file, its path shown.
    pub fn save(&mut self) {
        self.reauthorize();
        let Some(answer) = self
            .answer
            .as_ref()
            .filter(|a| !self.answer_previous && self.pending.is_none() && !a.hits.is_empty())
        else {
            self.message = "Nothing to save: ask first".into();
            return;
        };
        let Some(session) = &self.session else {
            return;
        };
        match session.save(answer) {
            Ok(path) => {
                self.message = "Saved for an agent".into();
                self.saved = Some(path);
            }
            Err(_) => self.message = "Save failed".into(),
        }
    }
    pub fn interpretation(&self) -> Option<&Interpretation> {
        self.read_interpretation.as_ref().or_else(|| {
            self.answer
                .as_ref()
                .filter(|_| !self.answer_previous)
                .map(|a| &a.interpretation)
        })
    }
    pub fn dispatch(&mut self, key: crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode;

        if self.help {
            match key.code {
                KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') => self.help = false,
                KeyCode::Down | KeyCode::Char('j') => self
                    .help_scroll
                    .set((self.help_scroll.get() + 1).min(self.help_max.get())),
                KeyCode::Up | KeyCode::Char('k') => self
                    .help_scroll
                    .set(self.help_scroll.get().saturating_sub(1)),
                KeyCode::PageDown => self
                    .help_scroll
                    .set((self.help_scroll.get() + 10).min(self.help_max.get())),
                KeyCode::PageUp => self
                    .help_scroll
                    .set(self.help_scroll.get().saturating_sub(10)),
                KeyCode::Home | KeyCode::Char('g') => self.help_scroll.set(0),
                KeyCode::End | KeyCode::Char('G') => self.help_scroll.set(self.help_max.get()),
                _ => {}
            }
            return;
        }
        if self.health_detail {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.health_detail = false,
                KeyCode::Char('r') => self.refresh_health(),
                KeyCode::Down | KeyCode::Char('j') => self
                    .health_scroll
                    .set((self.health_scroll.get() + 1).min(self.health_max.get())),
                KeyCode::Up | KeyCode::Char('k') => self
                    .health_scroll
                    .set(self.health_scroll.get().saturating_sub(1)),
                KeyCode::PageDown => self
                    .health_scroll
                    .set((self.health_scroll.get() + 10).min(self.health_max.get())),
                KeyCode::PageUp => self
                    .health_scroll
                    .set(self.health_scroll.get().saturating_sub(10)),
                KeyCode::Home | KeyCode::Char('g') => self.health_scroll.set(0),
                KeyCode::End | KeyCode::Char('G') => self.health_scroll.set(self.health_max.get()),
                _ => {}
            }
            return;
        }
        if self.candidates.is_some() {
            self.reauthorize();
            if let Some(mut candidates) = self.candidates.take() {
                if candidates.dispatch(key, self) {
                    self.candidates = Some(candidates);
                }
            }
            return;
        }
        if let Some(draft) = self.filter_draft.as_mut() {
            match draft.dispatch(key) {
                filters::Edit::Stay => {}
                filters::Edit::Cancel => self.filter_draft = None,
                filters::Edit::Apply(values) => {
                    self.filters = values;
                    self.filter_draft = None;
                    self.rerun_question();
                }
            }
            return;
        }
        if self.input.is_some() {
            let command = super::super::keymap::resolve(&Mode::Search(Input::default()), key);
            match command {
                Command::InputSubmit => self.submit(),
                Command::InputCancel => self.input = None,
                command => {
                    let input = self.input.as_mut().expect("editing state was checked");
                    match command {
                        Command::InputChar(c) => input.insert(c),
                        Command::InputBackspace => input.backspace(),
                        Command::InputDelete => input.delete(),
                        Command::InputLeft => input.left(),
                        Command::InputRight => input.right(),
                        Command::InputHome => input.home(),
                        Command::InputEnd => input.end(),
                        Command::InputClear => input.clear(),
                        _ => {}
                    }
                }
            }
            return;
        }

        if key.code == KeyCode::Char('X') {
            self.reauthorize();
            self.pending = None;
            let mut candidates = super::candidates::State::new(self);
            candidates.refresh(self.session.as_ref());
            self.candidates = Some(candidates);
            self.focus = Pane::Results;
            return;
        }
        if key.code == KeyCode::Char('?') {
            self.help = true;
            self.help_scroll.set(0);
            return;
        }
        if key.code == KeyCode::Char('h') {
            self.refresh_health();
            self.health_detail = true;
            self.health_scroll.set(0);
            return;
        }
        if key.code == KeyCode::Char('f') {
            self.filter_draft = Some(filters::Draft::new(&self.filters));
            return;
        }
        if key.code == KeyCode::Char('z') {
            self.filters = Filters::default();
            self.rerun_question();
            return;
        }
        if key.code == KeyCode::Char('/') {
            self.begin_ask();
            return;
        }
        if key.code == KeyCode::Char('s') {
            self.save();
            return;
        }
        if key.code == KeyCode::Esc && self.pending.is_some() {
            self.pending = None;
            self.message = "Ready".into();
            return;
        }
        if self.focus == Pane::Results && self.answer.is_some() {
            let last = self
                .answer
                .as_ref()
                .map_or(0, |a| a.hits.len().saturating_sub(1));
            let next = match key.code {
                KeyCode::Down | KeyCode::Char('j') => Some((self.selected + 1).min(last)),
                KeyCode::Up | KeyCode::Char('k') => Some(self.selected.saturating_sub(1)),
                KeyCode::Home | KeyCode::Char('g') => Some(0),
                KeyCode::End | KeyCode::Char('G') => Some(last),
                _ => None,
            };
            if let Some(next) = next {
                self.selected = next;
                self.source = None;
                self.source_failed = false;
                self.last_selected.set(None);
                return;
            }
            match key.code {
                KeyCode::PageDown => {
                    self.answer_scroll
                        .set((self.answer_scroll.get() + 10).min(self.answer_max.get()));
                    self.last_selected.set(Some(self.selected));
                    return;
                }
                KeyCode::PageUp => {
                    self.answer_scroll
                        .set(self.answer_scroll.get().saturating_sub(10));
                    self.last_selected.set(Some(self.selected));
                    return;
                }
                _ => {}
            }
        }
        if self.focus == Pane::Source {
            let next = match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    Some((self.source_scroll.get() + 1).min(self.source_max.get()))
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    Some(self.source_scroll.get().saturating_sub(1))
                }
                KeyCode::PageDown => {
                    Some((self.source_scroll.get() + 10).min(self.source_max.get()))
                }
                KeyCode::PageUp => Some(self.source_scroll.get().saturating_sub(10)),
                KeyCode::Home | KeyCode::Char('g') => Some(0),
                KeyCode::End | KeyCode::Char('G') => Some(self.source_max.get()),
                _ => None,
            };
            if let Some(next) = next {
                self.source_scroll.set(next);
                return;
            }
            match key.code {
                KeyCode::Right => {
                    self.source_column = self
                        .source_column
                        .saturating_add(8)
                        .min(self.source_column_max.get());
                    return;
                }
                KeyCode::Left => {
                    self.source_column = self.source_column.saturating_sub(8);
                    return;
                }
                _ => {}
            }
        }
        let panes = [
            Pane::State,
            Pane::Job,
            Pane::Plan,
            Pane::Results,
            Pane::Source,
        ];
        let at = panes.iter().position(|p| *p == self.focus).unwrap_or(0);
        match key.code {
            KeyCode::Tab => self.focus = panes[(at + 1) % 5],
            KeyCode::BackTab => self.focus = panes[(at + 4) % 5],
            KeyCode::Char(c @ '1'..='5') => self.focus = panes[(c as u8 - b'1') as usize],
            KeyCode::Down | KeyCode::Char('j') if self.focus == Pane::State => self.step_store(1),
            KeyCode::Up | KeyCode::Char('k') if self.focus == Pane::State => self.step_store(-1),
            KeyCode::Home | KeyCode::Char('g') if self.focus == Pane::State => {
                self.step_store(isize::MIN)
            }
            KeyCode::End | KeyCode::Char('G') if self.focus == Pane::State => {
                self.step_store(isize::MAX)
            }
            KeyCode::PageDown if self.focus == Pane::State => self.step_store(10),
            KeyCode::PageUp if self.focus == Pane::State => self.step_store(-10),
            KeyCode::Char(' ') if self.focus == Pane::State => self.toggle_store(),
            KeyCode::Enter if self.focus == Pane::State => {
                // Picking a collection: with no selection made yet, Enter asks the cursor's alone.
                if !self.selection_explicit {
                    if let Some(store) = self.cursor_store() {
                        self.checked = vec![store];
                        self.selection_explicit = true;
                    }
                }
                self.begin_ask()
            }
            KeyCode::Enter if self.focus == Pane::Results => self.open_selected_source(),
            KeyCode::Char('r') => {
                if self.focus != Pane::Job && self.notice.is_some() && self.request.is_some() {
                    if self.session.is_none() {
                        self.refresh_health();
                    }
                    if self.session.is_some() {
                        self.rerun_question();
                    }
                } else {
                    self.refresh_health();
                }
            }
            KeyCode::Right if self.focus == Pane::Job => {
                self.exact_column = self.exact_column.saturating_add(8)
            }
            KeyCode::Left if self.focus == Pane::Job => {
                self.exact_column = self.exact_column.saturating_sub(8)
            }
            KeyCode::Esc => self.focus = Pane::Results,
            _ => {}
        }
    }

    fn narrow_filters(&self) -> Vec<String> {
        let value = |s: &str| {
            if s.trim().is_empty() {
                "any".into()
            } else {
                format!("{} set", s.trim())
            }
        };
        vec![
            format!(
                "Project {} · Kind {}",
                value(&self.filters.project),
                value(&self.filters.kind)
            ),
            format!(
                "From {}  to {}",
                value(&self.filters.from),
                value(&self.filters.to)
            ),
            "f edit · parsed filters in answers".into(),
        ]
    }
    fn wide_filters(&self) -> Vec<String> {
        let parsed = self.interpretation();
        let value = |explicit: &str, parsed: Option<String>| {
            if !explicit.trim().is_empty() {
                format!("{} · set", explicit.trim())
            } else if let Some(value) = parsed.filter(|v| !v.is_empty()) {
                format!("{value} · from question")
            } else {
                "any".into()
            }
        };
        let stores = if let Some(parsed) = parsed {
            parsed
                .stores
                .iter()
                .filter(|kind| {
                    self.session
                        .as_ref()
                        .is_none_or(|session| session.side.allows_store(**kind))
                })
                .map(|s| s.name())
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            self.checked
                .iter()
                .map(|s| s.name())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut lines = Vec::new();
        if !self.question.is_empty() {
            lines.push(format!("Question: {}", self.question));
        }
        lines.extend([
            format!(
                "Stores: {}{}",
                if stores.is_empty() {
                    "unavailable"
                } else {
                    &stores
                },
                if self.selection_explicit {
                    " · set"
                } else if parsed.is_some() {
                    " · from question"
                } else {
                    ""
                }
            ),
            format!(
                "Project: {}",
                value(&self.filters.project, parsed.map(|p| p.projects.join(", ")))
            ),
            format!(
                "From: {}",
                value(&self.filters.from, parsed.and_then(|p| p.from.clone()))
            ),
            format!(
                "To: {}",
                value(&self.filters.to, parsed.and_then(|p| p.to.clone()))
            ),
            format!("Days: {}", value("", parsed.map(|p| p.dates.join(", ")))),
            format!(
                "Kind: {}",
                value(&self.filters.kind, parsed.map(|p| p.kinds.join(", ")))
            ),
            format!(
                "Order: {}",
                parsed.map_or("any", |p| if p.series {
                    "date · from question"
                } else {
                    "relevance · from question"
                })
            ),
        ]);
        if !self.question.is_empty() || parsed.is_some() {
            lines.push(format!(
                "Terms: {}",
                value("", parsed.map(|p| p.terms.join(", ")))
            ));
        }
        lines
    }
    pub fn listed_stores(&self) -> Vec<StoreKind> {
        if self.stores.is_empty() {
            self.session
                .as_ref()
                .map_or_else(Vec::new, Session::default_stores)
        } else {
            self.stores.iter().map(|s| s.store).collect()
        }
    }
    pub fn cursor_store(&self) -> Option<StoreKind> {
        self.listed_stores().get(self.cursor).copied()
    }
    pub fn toggle_store(&mut self) {
        let Some(store) = self.cursor_store() else {
            return;
        };
        if self.checked.contains(&store) {
            if self.checked.len() == 1 {
                self.message = "Select at least one store".into();
                return;
            }
            self.checked.retain(|s| *s != store);
        } else {
            self.checked.push(store);
        }
        self.selection_explicit = true;
        self.notice = None;
        self.answer_previous = self.answer.is_some();
        self.read_interpretation = None;
        self.message = "Ready".into();
    }
    pub fn step_store(&mut self, delta: isize) {
        self.cursor = self
            .cursor
            .saturating_add_signed(delta)
            .min(self.listed_stores().len().saturating_sub(1));
        self.exact_column = 0;
    }
}

fn unknown(value: Option<&str>) -> &str {
    value.filter(|s| !s.is_empty()).unwrap_or("unknown")
}

fn compact_stamp(stamp: Option<&str>) -> String {
    let Some(stamp) = stamp.filter(|s| s.len() >= 16 && s.is_ascii()) else {
        return "unknown".into();
    };
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = stamp
        .get(5..7)
        .and_then(|s| s.parse::<usize>().ok())
        .and_then(|m| m.checked_sub(1))
        .and_then(|m| months.get(m));
    match month {
        Some(month) => format!("{} {month} {}", &stamp[8..10], &stamp[11..16]),
        None => "unknown".into(),
    }
}

fn health(store: Option<&StoreStatus>) -> Vec<String> {
    let Some(store) = store else {
        return vec![
            "sources unknown · passages unknown".into(),
            "size unknown".into(),
            "updated unknown · unknown ms".into(),
            "unavailable · freshness unknown".into(),
        ];
    };
    if !store.built {
        return vec![
            "sources unknown · passages unknown".into(),
            "size unknown".into(),
            "updated unknown · unknown ms".into(),
            "not built · freshness unknown".into(),
        ];
    }
    let size = super::health::human_size(store.bytes);
    vec![
        format!("sources {} · passages {}", store.units, store.passages),
        format!("size {} bytes ({size})", store.bytes),
        format!(
            "updated {} · {} ms",
            unknown(store.updated_at.as_deref()),
            unknown(store.update_ms.as_deref())
        ),
        "ready · freshness unknown".into(),
    ]
}

#[allow(clippy::too_many_arguments)]
fn pane(
    f: &mut Frame,
    area: Rect,
    theme: &Theme,
    title: &str,
    focused: bool,
    hints: Vec<(&str, &str)>,
    lines: Vec<Line<'static>>,
    wrap: bool,
) {
    let block = widgets::named_pane_block(theme, title, focused, Vec::new(), None, hints);
    let mut paragraph = Paragraph::new(lines)
        .style(widgets::text(theme))
        .block(block);
    if wrap {
        paragraph = paragraph.wrap(Wrap { trim: false });
    }
    f.render_widget(paragraph, area);
}
fn lines(values: Vec<String>) -> Vec<Line<'static>> {
    values
        .into_iter()
        .map(|s| Line::raw(format::safe(&s)))
        .collect()
}

pub fn draw(f: &mut Frame, areas: ui::Areas, app: &App, theme: &Theme) {
    let view = &app.memory;
    let stores = view
        .listed_stores()
        .iter()
        .enumerate()
        .map(|(i, kind)| {
            let selected = if view.cursor == i { ">" } else { " " };
            let checked = if view.checked.contains(kind) {
                "x"
            } else {
                " "
            };
            let metadata = view.stores.iter().find(|s| s.store == *kind);
            let counts = match metadata {
                Some(s) if s.built => format!(
                    "{:>4} · {}",
                    s.units,
                    compact_stamp(s.updated_at.as_deref())
                ),
                Some(_) => "not built".into(),
                None => "unavailable".into(),
            };
            Line::styled(
                format!(" {selected} [{checked}] {:<9} {counts}", kind.name()),
                if view.cursor == i {
                    widgets::selected_style(theme)
                } else {
                    widgets::text(theme)
                },
            )
        })
        .collect();
    pane(
        f,
        areas.state,
        theme,
        "¹stores",
        view.focus == Pane::State,
        vec![("Space", "select"), ("Enter", "ask")],
        stores,
        false,
    );
    let store = view.stores.get(view.cursor);
    let title = format!(
        "²health · {}",
        view.cursor_store().map_or("unknown", |kind| kind.name())
    );
    let health = health(store)
        .into_iter()
        .map(|s| s.chars().skip(view.exact_column).collect())
        .collect();
    pane(
        f,
        areas.job,
        theme,
        &title,
        view.focus == Pane::Job,
        vec![("r", "read"), ("Left/Right", "exact values")],
        lines(health),
        false,
    );
    pane(
        f,
        areas.plan,
        theme,
        "³filters",
        view.focus == Pane::Plan,
        vec![("f", "edit")],
        lines(if areas.wide {
            view.wide_filters()
        } else {
            view.narrow_filters()
        }),
        areas.wide,
    );
    if let Some(candidates) = &view.candidates {
        super::candidates::draw(f, &areas, view, candidates, theme);
    } else {
        answers::draw(f, areas.results, view, theme, areas.wide);
        source::draw(f, areas.source, view, theme);
    }
    let bg = Style::default().bg(theme.bar_bg);
    let suffix = format!("{}  [ MEMORY ] ", view.caller_label);
    let prefix = format!(" LORENGINE  v{}   ", app.version);
    let remaining = (areas.top.width as usize)
        .saturating_sub(Line::raw(&suffix).width() + Line::raw(&prefix).width() + 1);
    let project = format::truncate_middle(&format::home_path(&app.root), remaining);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                " LORENGINE",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  v{}   ", app.version), widgets::dim(theme)),
            Span::styled(project, widgets::text(theme)),
        ]))
        .style(bg),
        areas.top,
    );
    let suffix_width = Line::raw(&suffix).width() as u16;
    let right = Rect {
        x: areas.top.right().saturating_sub(suffix_width),
        width: suffix_width,
        ..areas.top
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(format!("{}  ", view.caller_label), widgets::text(theme)),
            widgets::badge("[ MEMORY ]", theme.badge_bg, theme.fg_bright),
            Span::raw(" "),
        ]))
        .style(bg),
        right,
    );
    if let Some(input) = view.candidates.as_ref().and_then(|c| c.input.as_ref()) {
        ui::shell::draw_input(
            f,
            areas.bottom,
            theme,
            "SINCE",
            theme.cyan,
            "since date",
            input,
            bg,
        );
        return;
    }
    if let Some(input) = &view.input {
        ui::shell::draw_input(f, areas.bottom, theme, "ASK", theme.cyan, "ask", input, bg);
        return;
    }
    if view.pending.is_some() && view.candidates.is_none() {
        let mut footer = vec![Span::raw(" ")];
        footer.extend(ui::shell::hint_spans(
            theme,
            &[("Esc", "cancel"), ("q", "quit")],
        ));
        f.render_widget(Paragraph::new(Line::from(footer)).style(bg), areas.bottom);
    } else {
        let mut footer = vec![Span::styled(
            format!(
                " {} · ",
                format::safe(view.candidates.as_ref().map_or(
                    if view.notice.is_some() {
                        "Ready"
                    } else {
                        view.message.as_str()
                    },
                    |c| c.status.as_str()
                ))
            ),
            widgets::text(theme),
        )];
        footer.extend(ui::shell::hint_spans(
            theme,
            if view.candidates.is_some() {
                &[("/", "since"), ("?", "help"), ("q", "quit")]
            } else {
                &[
                    ("/", "ask"),
                    ("f", "filters"),
                    ("s", "save"),
                    ("h", "health"),
                    ("X", "candidates"),
                    ("m", "index"),
                    ("?", "help"),
                    ("q", "quit"),
                ]
            },
        ));
        f.render_widget(Paragraph::new(Line::from(footer)).style(bg), areas.bottom);
    }
    if view.health_detail {
        super::health::draw(
            f,
            Rect {
                height: areas.results.height + areas.source.height,
                ..areas.results
            },
            view,
            theme,
        );
    }
    if view.help {
        super::help::draw(
            f,
            Rect {
                height: areas.results.height + areas.source.height,
                ..areas.results
            },
            view,
            theme,
        );
    }
    if let Some(draft) = &view.filter_draft {
        filters::draw(f, draft, theme);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    fn picker() -> View {
        let statuses = [
            (StoreKind::Campaigns, 12, 84, 98304, "3"),
            (StoreKind::Decisions, 8, 32, 65536, "2"),
        ]
        .into_iter()
        .map(|(store, units, passages, bytes, ms)| StoreStatus {
            store,
            path: format!("/example/{}.sqlite", store.name()).into(),
            built: true,
            passages,
            units,
            bytes,
            updated_at: Some("2026-10-23 21:09:50".into()),
            update_ms: Some(ms.into()),
        })
        .collect();
        View {
            caller_label: format!(
                "{} · working",
                lorengine::query_stores::CallerIdentity::Worker.label()
            ),
            stores: statuses,
            checked: vec![StoreKind::Campaigns, StoreKind::Decisions],
            ..Default::default()
        }
    }

    fn projected(
        text: &str,
        location: lorengine::query_stores::SourceLocation,
    ) -> lorengine::query_stores::SourceProjection {
        lorengine::query_stores::SourceProjection {
            text: Some(text.into()),
            location,
            comparison: lorengine::query_stores::SourceComparison::Unknown,
            indexed_blake3: None,
            current_blake3: String::new(),
            truncated: false,
        }
    }
    #[test]
    fn l04_store_picker_capture_and_geometry() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        app.root = "/example/project".into();
        app.memory_active = true;
        app.memory = picker();
        for (w, h) in [(160, 48), (100, 30)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let rows: Vec<String> = (0..h)
                .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect())
                .collect();
            let shown = rows.join("\n") + "\n";
            assert!(shown.contains("Worker · working"));
            assert!(shown.contains("Choose a store, then / ask"));
            assert!(shown.contains("sources 12 · passages 84"));
            assert!(shown.contains("size 98304 bytes (96 KiB)"));
            assert!(!shown.contains("voice"));
            assert_eq!(rows.len(), h as usize);
            assert!(rows.iter().all(|s| Line::raw(s).width() == w as usize));
            if let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") {
                std::fs::write(
                    std::path::Path::new(&out).join(format!("store-picker-r3-{w}x{h}.txt")),
                    shown,
                )
                .unwrap();
            }
        }
    }

    #[test]
    fn l04_store_picker_never_deselects_last_and_health_follows_cursor() {
        let mut view = picker();
        view.toggle_store();
        assert_eq!(view.checked, vec![StoreKind::Decisions]);
        view.step_store(1);
        view.toggle_store();
        assert_eq!(view.message, "Select at least one store");
        assert_eq!(
            health(view.stores.get(view.cursor))[0],
            "sources 8 · passages 32"
        );
        view.step_store(isize::MAX);
        view.step_store(-1);
        assert_eq!(view.cursor, 0);
    }
    #[test]
    fn l04_question_editor_keeps_q_m_and_question_mark_literal() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut view = View::default();
        view.begin_ask();
        for c in ['q', 'm', '?'] {
            view.dispatch(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(view.input.as_ref().unwrap().text, "qm?");
        assert!(view.pending.is_none());
        view.dispatch(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(view.input.is_none());
        assert!(view.question.is_empty());
    }
    #[test]
    fn l04_wide_interpretation_lists_only_core_permitted_stores() {
        use lorengine::query_stores::SpokenSide;
        let mut view = picker();
        view.session = Some(Session::fixture(
            std::path::PathBuf::from("/example/stores"),
            SpokenSide {
                identity: lorengine::query_stores::CallerIdentity::Worker,
                allowed: false,
                reason: "planted worker".into(),
            },
        ));
        view.answer = Some(Answer {
            asked: "checkpoint".into(),
            interpretation: Interpretation {
                stores: StoreKind::ALL.to_vec(),
                ..Default::default()
            },
            hits: Vec::new(),
            total: 0,
            notes: Vec::new(),
            milliseconds: 0,
        });
        let shown = view.wide_filters().join("\n");
        assert!(shown.contains("campaigns, decisions"));
        assert!(!shown.contains("voice"));
    }
    fn campaign() -> View {
        use lorengine::query_stores::{self, ask, text::Names, Sources, SpokenSide};
        let temp = tempfile::tempdir().unwrap();
        let sources = Sources::under_home(temp.path());
        let campaign = sources.runs.join("lorengine/2026-10-23_checkpoint");
        std::fs::create_dir_all(&campaign).unwrap();
        std::fs::write(
            campaign.join("OUTCOME.md"),
            "# Checkpoint update\n\n## Outcome\nThe checkpoint update keeps attributed evidence.\n",
        )
        .unwrap();
        let folder = temp.path().join("stores");
        query_stores::update(&folder, &sources, &[StoreKind::Campaigns]).unwrap();
        let request = AskRequest {
            question: "checkpoint update".into(),
            stores: vec![StoreKind::Campaigns],
            kind: Some("campaign".into()),
            limit: 20,
            ..Default::default()
        };
        let mut answer = ask::ask(
            &folder,
            &Names::default(),
            &request,
            &SpokenSide {
                identity: lorengine::query_stores::CallerIdentity::Worker,
                allowed: false,
                reason: "planted worker".into(),
            },
        )
        .unwrap();
        assert!(!answer.hits.is_empty());
        answer.hits.truncate(1);
        answer.total = 1;
        let hit = &mut answer.hits[0];
        hit.passage.reference = "Example entry".into();
        hit.passage.standing = "closed".into();
        hit.passage.date = Some("2026-10-23".into());
        hit.passage.date_end = None;
        hit.passage.path = "/example/campaigns.md".into();
        hit.passage.line = 12;
        hit.passage.locator.clear();
        hit.passage.category.clear();
        hit.passage.projects.clear();
        hit.excerpt = "Campaign closed 2026-10-23; verdict: met.".into();
        hit.passage.text = hit.excerpt.clone();
        let mut view = picker();
        view.checked = vec![StoreKind::Campaigns];
        view.selection_explicit = true;
        view.filters.kind = "campaign".into();
        view.question = request.question.clone();
        view.request = Some(request);
        view.answer = Some(answer);
        view.source = Some(projected(
            "Campaign closed 2026-10-23; verdict: met.\nThe source remains available.",
            lorengine::query_stores::SourceLocation::Lines { start: 12, end: 13 },
        ));
        view.focus = Pane::Source;
        view
    }

    #[test]
    fn l04_campaign_answers_source_capture_and_scrolling() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        app.root = "/example/project".into();
        app.memory_active = true;
        app.memory = campaign();
        for (w, h) in [(160, 48), (100, 30)] {
            app.memory.source_scroll.set(0);
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let rows: Vec<String> = (0..h)
                .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect())
                .collect();
            let shown = rows.join("\n") + "\n";
            assert!(shown.contains("Campaign closed 2026-10-23; verdict: met."));
            assert!(shown.contains("/example/campaigns.md:12"));
            assert!(shown.contains("Source comparison Unknown"));
            assert!(shown.contains("1 shown / 1 match · selected 1"));
            assert!(rows.iter().all(|row| Line::raw(row).width() == w as usize));
            if let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") {
                std::fs::write(
                    std::path::Path::new(&out).join(format!("campaign-answers-source-{w}x{h}.txt")),
                    shown,
                )
                .unwrap();
            }
            use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
            app.memory
                .dispatch(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
            let end = app.memory.source_scroll.get();
            app.memory
                .dispatch(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
            assert_eq!(app.memory.source_scroll.get(), end.saturating_sub(1));
        }
    }
    #[test]
    fn l04_line_sources_are_numbered_without_a_format_classifier() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        app.memory_active = true;
        app.memory = campaign();
        let hit = &mut app.memory.answer.as_mut().unwrap().hits[0];
        hit.passage.kind = "decision".into();
        hit.passage.path = "/example/ledger.json".into();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let shown = (0..30)
            .map(|y| {
                (0..100)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(shown.contains("> 12  Campaign closed"));
        assert!(!shown.contains("Indexed passage"));
    }
    fn mixed(own: bool) -> View {
        use lorengine::query_stores::SpokenSide;
        let mut view = campaign();
        view.selection_explicit = false;
        view.filters.kind.clear();
        view.checked = if own {
            StoreKind::ALL.to_vec()
        } else {
            vec![StoreKind::Campaigns, StoreKind::Decisions]
        };
        view.session = Some(Session::fixture(
            "/example/stores".into(),
            SpokenSide {
                identity: if own {
                    lorengine::query_stores::CallerIdentity::Own
                } else {
                    lorengine::query_stores::CallerIdentity::Worker
                },
                allowed: own,
                reason: "planted caller".into(),
            },
        ));
        view.caller_label = view.session.as_ref().unwrap().caller_label();
        if own {
            view.stores.insert(
                1,
                StoreStatus {
                    store: StoreKind::Voice,
                    path: "/example/voice.sqlite".into(),
                    built: true,
                    passages: 32,
                    units: 8,
                    bytes: 65536,
                    updated_at: Some("2026-10-23 21:09:50".into()),
                    update_ms: Some("2".into()),
                },
            );
        }
        let answer = view.answer.as_mut().unwrap();
        answer.interpretation.stores = view.checked.clone();
        answer.interpretation.kinds.clear();
        let mut campaign = answer.hits[0].clone();
        campaign.excerpt = "Campaign verdict: met.".into();
        campaign.passage.text = campaign.excerpt.clone();
        let mut decision = campaign.clone();
        decision.store = StoreKind::Decisions;
        decision.passage.kind = "decision".into();
        decision.passage.reference = "Example decision".into();
        decision.passage.standing = "stated".into();
        decision.passage.date = Some("2026-10-22".into());
        decision.passage.path = "/example/decisions.md".into();
        decision.passage.line = 8;
        decision.excerpt = "Keep checkpoint updates finite.".into();
        decision.passage.text = decision.excerpt.clone();
        let mut third = campaign.clone();
        third.passage.date = Some("2026-10-21".into());
        if own {
            third.store = StoreKind::Voice;
            third.passage.kind = "passage".into();
            third.passage.reference = "Example note".into();
            third.passage.standing = "source statement".into();
            third.passage.path = "/example/voice.md".into();
            third.passage.line = 0;
            third.passage.locator = "segment 6, char 0".into();
            third.excerpt = "Keep updates finite at a checkpoint.".into();
        } else {
            third.passage.reference = "Example earlier campaign".into();
            third.passage.line = 32;
            third.excerpt = "Campaign verdict: partly met.".into();
        }
        third.passage.text = third.excerpt.clone();
        answer.hits = vec![campaign, decision, third];
        answer.total = 3;
        view.focus = Pane::Results;
        view.source = Some(projected(
            "Campaign verdict: met.\nThe source remains available.",
            lorengine::query_stores::SourceLocation::Lines { start: 12, end: 13 },
        ));
        view.source_failed = false;
        view
    }

    #[test]
    fn l04_mixed_results_captures_keep_core_order_and_aligned_blocks() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let dir = tempfile::tempdir().unwrap();
        for own in [false, true] {
            let label = if own { "own" } else { "working" };
            for (w, h) in [(160, 48), (100, 30)] {
                let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
                app.root = "/example/project".into();
                app.memory_active = true;
                app.memory = mixed(own);
                let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
                for last in [false, true] {
                    if last {
                        app.memory
                            .dispatch(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
                        app.memory.source_scroll.set(0);
                        let passage = &app.memory.answer.as_ref().unwrap().hits[2].passage;
                        app.memory.source = Some(projected(
                            &passage.text,
                            lorengine::query_stores::source::passage_location(passage),
                        ));
                        app.memory.focus = Pane::Source;
                    }
                    terminal
                        .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
                        .unwrap();
                    let buffer = terminal.backend().buffer();
                    let rows: Vec<String> = (0..h)
                        .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect())
                        .collect();
                    let shown = rows.join("\n") + "\n";
                    assert!(shown.contains("3 shown / 3 matches"));
                    let areas = ui::layout(ratatui::layout::Rect::new(0, 0, w, h)).unwrap();
                    for row in rows
                        .iter()
                        .skip(areas.results.y as usize + 1)
                        .take(areas.results.height as usize - 2)
                    {
                        let body = row
                            .chars()
                            .skip(areas.results.x as usize + 1)
                            .take(areas.results.width as usize - 2)
                            .collect::<String>();
                        if body.contains("Campaign verdict")
                            || body.contains("Keep checkpoint")
                            || body.contains("/example/")
                            || body.contains("Example ")
                        {
                            assert!(
                                body.starts_with("     "),
                                "block content must align after the ordinal gutter: {body}"
                            );
                        }
                    }

                    if !own {
                        assert!(!shown.contains("voice"));
                    }
                    if own && last {
                        assert!(shown.contains("segment 6"));
                        assert!(!shown.contains("char 0"));
                        assert!(shown.contains("Your session · own"));
                        assert!(shown.contains("Keep updates finite at a checkpoint."));
                    }
                    if let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") {
                        let state = if last { "-last" } else { "" };
                        std::fs::write(
                            std::path::Path::new(&out)
                                .join(format!("mixed-{label}{state}-{w}x{h}.txt")),
                            shown,
                        )
                        .unwrap();
                    }
                }
                let hits = &app.memory.answer.as_ref().unwrap().hits;
                assert_eq!(
                    hits.iter()
                        .map(|h| h.passage.date.as_deref().unwrap())
                        .collect::<Vec<_>>(),
                    vec!["2026-10-23", "2026-10-22", "2026-10-21"]
                );
                assert_eq!(hits[1].passage.standing, "stated");
            }
        }
    }
    #[test]
    fn l04_filters_overlay_captures_at_both_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        app.root = "/example/project".into();
        app.memory_active = true;
        app.memory = mixed(false);
        app.memory.source = None;
        let draft = Filters {
            project: "lorengine".into(),
            from: "2026-10-01".into(),
            to: "2026-10-25".into(),
            kind: "campaign".into(),
        };
        app.memory.filter_draft = Some(filters::Draft::new(&draft));
        for (w, h) in [(160, 48), (100, 30)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let rows: Vec<String> = (0..h)
                .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect())
                .collect();
            let shown = rows.join("\n") + "\n";
            assert!(shown.contains("First date [2026-10-01"));
            assert!(shown.contains("Blank fields allow question parsing."));
            assert!(rows[3].contains("Filters"));
            assert!(rows[16].contains("Enter apply"));
            if let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") {
                std::fs::write(
                    std::path::Path::new(&out).join(format!("filters-{w}x{h}.txt")),
                    shown,
                )
                .unwrap();
            }
        }
    }

    #[test]
    fn l04_filter_cancel_is_atomic_and_apply_without_question_does_not_query() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut view = View::default();
        view.filters.project = "qroc".into();
        let original = view.filters.clone();
        view.dispatch(key(KeyCode::Char('f')));
        view.dispatch(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        view.dispatch(key(KeyCode::Char('q')));
        view.dispatch(key(KeyCode::Char('m')));
        assert_eq!(view.filter_draft.as_ref().unwrap().fields[0].text, "qm");
        view.dispatch(key(KeyCode::Esc));
        assert_eq!(view.filters, original);
        assert!(view.pending.is_none());
        view.dispatch(key(KeyCode::Char('f')));
        view.dispatch(key(KeyCode::Enter));
        assert!(view.filter_draft.is_none());
        assert!(view.pending.is_none());
        assert!(view.question.is_empty());
    }

    #[test]
    fn l04_invalid_filters_remain_open_without_changing_effective_overrides() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut view = View {
            filter_draft: Some(filters::Draft::new(&Filters {
                from: "2026-02-30".into(),
                ..Default::default()
            })),
            ..Default::default()
        };
        view.dispatch(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(view.filter_draft.as_ref().unwrap().error.is_some());
        assert_eq!(view.filters, Filters::default());
        assert!(view.pending.is_none());
    }
    #[test]
    fn l04_filter_reset_reruns_the_same_question_limit_and_clock() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use lorengine::query_stores::{text, CallerIdentity, SpokenSide};
        let dir = tempfile::tempdir().unwrap();
        let mut view = View {
            session: Some(Session::fixture(
                dir.path().join("stores"),
                SpokenSide {
                    identity: CallerIdentity::Worker,
                    allowed: false,
                    reason: "planted worker".into(),
                },
            )),
            ..Default::default()
        };
        view.question = "checkpoint update last week".into();
        view.filters.project = "qroc".into();
        view.request = Some(AskRequest {
            question: view.question.clone(),
            limit: 40,
            today: text::parse_iso("2026-10-25"),
            ..Default::default()
        });
        view.dispatch(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        let request = view.request.as_ref().unwrap();
        assert_eq!(request.question, "checkpoint update last week");
        assert_eq!(request.limit, 40);
        assert_eq!(request.today, text::parse_iso("2026-10-25"));
        assert_eq!(request.project, None);
        assert!(view.pending.is_some());
        view.drain();
    }
    #[test]
    fn l04_health_detail_capture_and_exact_permitted_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        app.root = "/example/project".into();
        app.memory_active = true;
        app.memory = picker();
        app.memory.health_detail = true;
        for (w, h) in [(160, 48), (100, 30)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let rows: Vec<String> = (0..h)
                .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect())
                .collect();
            let shown = rows.join("\n") + "\n";
            for field in [
                "Store health",
                "Sources 12 · Passages 84",
                "Size 98304 bytes (96 KiB)",
                "Update time 3 ms",
                "Sources 8 · Passages 32",
                "Freshness unknown",
            ] {
                assert!(shown.contains(field), "{field}");
            }
            assert!(!shown.contains("voice"));
            assert!(!shown.contains("⁵source"));
            if let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") {
                std::fs::write(
                    std::path::Path::new(&out).join(format!("health-{w}x{h}.txt")),
                    shown,
                )
                .unwrap();
            }
        }
    }
    #[test]
    fn l04_health_detail_returns_to_prior_focus_without_query_or_mutation() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut view = picker();
        view.focus = Pane::Source;
        view.source_scroll.set(9);
        view.dispatch(key(KeyCode::Char('h')));
        assert!(view.health_detail);
        view.health_max.set(20);
        view.dispatch(key(KeyCode::End));
        view.dispatch(key(KeyCode::Up));
        assert_eq!(view.health_scroll.get(), 19);
        view.dispatch(key(KeyCode::Char('r')));
        assert!(view.pending.is_none());
        assert!(view.request.is_none());
        view.dispatch(key(KeyCode::Char('q')));
        assert!(!view.health_detail);
        assert_eq!(view.focus, Pane::Source);
        assert_eq!(view.source_scroll.get(), 9);
    }
    #[test]
    fn l04_help_capture_and_return_preserves_view_without_reads() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        app.root = "/example/project".into();
        app.memory_active = true;
        app.memory = picker();
        app.memory.focus = Pane::Source;
        app.memory.source_scroll.set(9);
        app.memory.dispatch(key(KeyCode::Char('?')));
        for (w, h) in [(160, 48), (100, 30)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let shown = (0..h)
                .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>() + "\n")
                .collect::<String>();
            assert!(shown.contains("Memory help"));
            assert!(shown.contains("Ctrl-C        quit / cancel input"));
            assert!(shown.contains("Reads never start a model or daemon."));
            assert!(!shown.contains("⁵source"));
            assert!(!shown.contains("voice"));
            if let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") {
                std::fs::write(
                    std::path::Path::new(&out).join(format!("help-{w}x{h}.txt")),
                    shown,
                )
                .unwrap();
            }
        }
        app.memory.dispatch(key(KeyCode::Char('/')));
        app.memory.dispatch(key(KeyCode::Char('r')));
        assert!(app.memory.input.is_none());
        assert!(app.memory.pending.is_none());
        assert!(app.memory.request.is_none());
        for close in [KeyCode::Char('?'), KeyCode::Esc, KeyCode::Char('q')] {
            app.memory.help = true;
            app.memory.dispatch(key(close));
            assert!(!app.memory.help);
            assert_eq!(app.memory.focus, Pane::Source);
            assert_eq!(app.memory.source_scroll.get(), 9);
        }
    }

    #[test]
    fn l04_projected_source_captures_core_voice_location_and_truncation() {
        use lorengine::query_stores::{CallerIdentity, SourceComparison, SpokenSide};
        let dir = tempfile::tempdir().unwrap();
        let session = Session::fixture(
            dir.path().join("stores"),
            SpokenSide {
                identity: CallerIdentity::Own,
                allowed: true,
                reason: "planted own".into(),
            },
        );
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        app.root = "/example/project".into();
        app.memory_active = true;
        app.memory = mixed(true);
        app.memory.selected = 2;
        app.memory.focus = Pane::Source;
        let path = dir.path().join("voice.md");
        for truncated in [false, true] {
            let text = if truncated {
                "Finite checkpoint evidence. ".repeat(800)
            } else {
                "Keep updates finite at a checkpoint.".into()
            };
            std::fs::write(
                &path,
                format!("[6] {text}\n[8] Unrelated segment must not be shown.\n"),
            )
            .unwrap();
            let hit = &mut app.memory.answer.as_mut().unwrap().hits[2];
            hit.passage.path = path.to_string_lossy().into_owned();
            hit.passage.indexed_blake3 = None;
            app.memory.source = Some(session.open_source(hit).unwrap());
            hit.passage.path = "/example/voice.md".into();
            let projection = app.memory.source.as_ref().unwrap();
            assert_eq!(projection.comparison, SourceComparison::Unknown);
            assert_eq!(projection.truncated, truncated);
            assert_eq!(
                projection.text.as_ref().unwrap().chars().count(),
                text.chars().count().min(16000)
            );
            for (w, h) in [(160, 48), (100, 30)] {
                app.memory.source_scroll.set(0);
                let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
                terminal
                    .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
                    .unwrap();
                let buffer = terminal.backend().buffer();
                let shown = (0..h)
                    .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>() + "\n")
                    .collect::<String>();
                assert!(shown.contains("/example/voice.md · segment 6"));
                assert!(!shown.contains("char 0"));
                assert!(!shown.contains("Unrelated segment"));
                assert!(shown.contains("Source comparison Unknown"));
                if truncated {
                    assert!(shown.contains("passage truncated"));
                } else {
                    assert!(shown.contains("Keep updates finite at a checkpoint."));
                }
                if let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") {
                    let state = if truncated { "-truncated" } else { "" };
                    std::fs::write(
                        std::path::Path::new(&out)
                            .join(format!("projected-source{state}-{w}x{h}.txt")),
                        shown,
                    )
                    .unwrap();
                }
            }
        }
    }
    #[test]
    fn l04_changed_projection_keeps_indexed_and_current_passages_separate() {
        use lorengine::query_stores::SourceComparison;
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        app.memory_active = true;
        app.memory = campaign();
        let source = app.memory.source.as_mut().unwrap();
        source.comparison = SourceComparison::Changed;
        source.text = Some("Current checkpoint statement.".into());
        let mut terminal = Terminal::new(TestBackend::new(160, 48)).unwrap();
        terminal
            .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let shown = (0..48)
            .map(|y| {
                (0..160)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect::<String>();
        assert!(shown.contains("Source comparison Changed"));
        assert!(shown.contains("Source changed since this answer"));
        assert!(shown.contains("Indexed passage"));
        assert!(shown.contains("Current source"));
        assert!(shown.contains("Campaign closed 2026-10-23; verdict: met."));
        assert!(shown.contains("Current checkpoint statement."));
    }
    fn candidate_fixture(
        dir: &std::path::Path,
        own: bool,
    ) -> (View, super::super::candidates::State) {
        use lorengine::query_stores::{self, CallerIdentity, Sources, SpokenSide};
        let sources = Sources::under_home(dir);
        let note = sources
            .voice
            .join("2026-10-21-2026-10-21-18_56/corrected_transcript.md");
        std::fs::create_dir_all(note.parent().unwrap()).unwrap();
        std::fs::write(&note, "# Corrected transcript\n\n---\n\n[0] Shared build folders and shared target folders keep one project build.\n").unwrap();
        std::fs::write(&sources.agents, "# Sample rule\n\nUse private build folders and separate target folders for each project build.\n").unwrap();
        let folder = dir.join("stores");
        query_stores::update(&folder, &sources, &[StoreKind::Voice, StoreKind::Decisions]).unwrap();
        let mut view = mixed(own);
        view.session = Some(Session::fixture(
            folder,
            SpokenSide {
                identity: if own {
                    CallerIdentity::Own
                } else {
                    CallerIdentity::Worker
                },
                allowed: own,
                reason: "planted caller".into(),
            },
        ));
        view.focus = Pane::Results;
        let mut state = super::super::candidates::State::new(&view);
        state.since = "2026-10-18".into();
        state.report = Some(
            view.session
                .as_ref()
                .unwrap()
                .candidates(&state.since, 20)
                .unwrap(),
        );
        (view, state)
    }
    #[test]
    fn l04_candidate_capture_uses_shared_report_and_redacts_closed_caller() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        app.root = "/example/project".into();
        app.memory_active = true;
        for own in [true, false] {
            let (mut view, mut state) = candidate_fixture(dir.path(), own);
            if own {
                assert!(!state.report.as_ref().unwrap().candidates.is_empty());
                for c in &mut state.report.as_mut().unwrap().candidates {
                    c.his.passage.reference = "Example statement".into();
                    c.his.passage.path = "/example/voice.md".into();
                    c.rule.passage.reference = "Example rule".into();
                    c.rule.passage.path = "/example/rules.md".into();
                }
            }
            view.candidates = Some(state);
            app.memory = view;
            let label = if own { "own" } else { "working" };
            for (w, h) in [(160, 48), (100, 30)] {
                let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
                for last in [false, true] {
                    if last {
                        app.memory
                            .candidates
                            .as_ref()
                            .unwrap()
                            .scroll
                            .set(usize::MAX);
                    } else {
                        app.memory.candidates.as_ref().unwrap().scroll.set(0);
                    }
                    terminal
                        .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
                        .unwrap();
                    let buffer = terminal.backend().buffer();
                    let shown = (0..h)
                        .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>() + "\n")
                        .collect::<String>();
                    assert!(shown.contains("Contradiction candidates"));
                    assert!(shown.contains("Candidates for review · no rules changed"));
                    assert_eq!(
                        shown.matches("Since 2026-10-18").count(),
                        if w >= 160 { 1 } else { 2 }
                    );
                    let areas = ui::layout(ratatui::layout::Rect::new(0, 0, w, h)).unwrap();
                    for row in shown
                        .lines()
                        .skip(areas.results.y as usize + 1)
                        .take(areas.results.height as usize - 2)
                    {
                        let body = row
                            .chars()
                            .skip(areas.results.x as usize + 1)
                            .take(areas.results.width as usize - 2)
                            .collect::<String>();
                        if ["Shared subjects:", "Opposed subjects:", "Opposed terms:"]
                            .iter()
                            .any(|field| body.contains(field))
                        {
                            assert!(
                                body.starts_with("     "),
                                "candidate content must align after ordinal: {body}"
                            );
                        }
                    }
                    if own {
                        assert!(shown.contains("shared or private"));
                        assert!(shown.contains("Shared subjects:"));
                        assert!(shown.contains("Opposed subjects:"));
                        if last {
                            assert!(shown.contains("/example/rules.md:"));
                        } else {
                            assert!(shown.contains("Statement · Example statement"));
                        }
                    } else {
                        assert!(shown.contains("Private sources unavailable in this session"));
                        for private in [
                            "voice",
                            "Example statement",
                            "Example rule",
                            "shown",
                            "/example/rules",
                        ] {
                            assert!(!shown.contains(private), "{private}");
                        }
                    }
                    if let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") {
                        let state = if last { "-last" } else { "" };
                        std::fs::write(
                            std::path::Path::new(&out)
                                .join(format!("candidates-{label}{state}-{w}x{h}.txt")),
                            shown,
                        )
                        .unwrap();
                    }
                }
            }
        }
    }
    #[test]
    fn l04_candidates_validate_since_restore_pair_and_join_owned_read() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let dir = tempfile::tempdir().unwrap();
        let (mut view, mut state) = candidate_fixture(dir.path(), true);
        assert!(!state.report.as_ref().unwrap().candidates.is_empty());
        assert_eq!(view.focus, Pane::Results);
        assert!(state.dispatch(key(KeyCode::Enter), &mut view));
        assert!(state.original_open);
        assert_eq!(view.focus, Pane::Source);
        assert!(state
            .projection
            .as_ref()
            .unwrap()
            .text
            .as_ref()
            .unwrap()
            .contains("Shared build folders"));
        assert!(state.dispatch(key(KeyCode::Esc), &mut view));
        assert!(!state.original_open);
        assert!(state.dispatch(key(KeyCode::Char(']')), &mut view));
        assert_eq!(state.side, 1);
        assert!(state.dispatch(key(KeyCode::Enter), &mut view));
        assert!(state.original_open);
        assert!(state
            .projection
            .as_ref()
            .unwrap()
            .text
            .as_ref()
            .unwrap()
            .contains("private build folders"));
        assert!(state.dispatch(key(KeyCode::Esc), &mut view));
        assert!(!state.original_open);
        assert!(state.dispatch(key(KeyCode::Char('/')), &mut view));
        state.input.as_mut().unwrap().clear();
        for c in "2026-02-30".chars() {
            state.input.as_mut().unwrap().insert(c);
        }
        assert!(state.dispatch(key(KeyCode::Enter), &mut view));
        assert!(state.input.is_some());
        assert_eq!(state.since, "2026-10-18");
        assert!(state.pending.is_none());
        state.dispatch(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &mut view,
        );
        assert!(state.input.is_none());
        state.refresh(view.session.as_ref());
        assert!(state.pending.is_some());
        view.candidates = Some(state);
        view.drain();
        assert!(view.candidates.as_ref().unwrap().pending.is_none());
        let mut state = view.candidates.take().unwrap();
        assert!(!state.dispatch(key(KeyCode::Esc), &mut view));
        assert_eq!(view.focus, state.prior_focus);
    }
    #[test]
    fn l04_candidate_since_error_stays_visible_while_editing() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let dir = tempfile::tempdir().unwrap();
        let (mut view, mut state) = candidate_fixture(dir.path(), true);
        state.dispatch(key(KeyCode::Char('/')), &mut view);
        state.input.as_mut().unwrap().clear();
        for c in "2026-02-30".chars() {
            state.input.as_mut().unwrap().insert(c);
        }
        state.dispatch(key(KeyCode::Enter), &mut view);
        assert!(state.input_error.is_some());
        for c in &mut state.report.as_mut().unwrap().candidates {
            c.his.passage.reference = "Example statement".into();
            c.his.passage.path = "/example/voice.md".into();
            c.rule.passage.reference = "Example rule".into();
            c.rule.passage.path = "/example/rules.md".into();
        }
        view.candidates = Some(state);
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        app.root = "/example/project".into();
        app.memory_active = true;
        app.memory = view;
        for (w, h) in [(160, 48), (100, 30)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let shown = (0..h)
                .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>() + "\n")
                .collect::<String>();
            assert!(shown.contains("SINCE"));
            assert!(shown.contains("2026-02-30"));
            assert!(shown.contains("Date must be YYYY-MM-DD"));
            if let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") {
                std::fs::write(
                    std::path::Path::new(&out).join(format!("candidates-since-error-{w}x{h}.txt")),
                    shown,
                )
                .unwrap();
            }
        }
    }
    #[test]
    fn l04_loading_capture_labels_previous_data_and_cancel_joins_read() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc,
        };
        struct Release(Option<mpsc::Sender<()>>);
        impl Drop for Release {
            fn drop(&mut self) {
                if let Some(sender) = self.0.take() {
                    let _ = sender.send(());
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        for previous in [true, false] {
            let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
            app.root = "/example/project".into();
            app.memory_active = true;
            app.memory = if previous { campaign() } else { picker() };
            app.memory.question = "checkpoint update".into();
            app.memory.answer_previous = previous;
            app.memory.focus = Pane::Results;
            app.memory.message = "Reading stores…".into();
            let source_before = serde_json::to_value(&app.memory.source).unwrap();
            let answer_before = serde_json::to_value(&app.memory.answer).unwrap();
            let (sender, receiver) = mpsc::channel();
            let release = Release(Some(sender));
            let finished = Arc::new(AtomicBool::new(false));
            let worker_finished = finished.clone();
            app.memory.pending = Some(Pending::start(move || {
                let _ = receiver.recv();
                worker_finished.store(true, Ordering::SeqCst);
                Err(lorengine::Error::Protocol("planted cancelled read".into()))
            }));
            for (w, h) in [(160, 48), (100, 30)] {
                app.memory.answer_scroll.set(0);
                app.memory.last_selected.set(None);
                let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
                terminal
                    .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
                    .unwrap();
                let buffer = terminal.backend().buffer();
                let shown = (0..h)
                    .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>() + "\n")
                    .collect::<String>();
                assert_eq!(shown.matches("Question: checkpoint update").count(), 1);
                assert_eq!(shown.matches("Reading stores…").count(), 1);
                if w >= 160 {
                    assert!(shown.contains("Terms: any"));
                    assert!(!shown.contains("Terms: checkpoint"));
                }
                for false_result in [
                    "0 shown",
                    "0 matches",
                    "No matching passages",
                    "Choose a store, then / ask",
                ] {
                    assert!(!shown.contains(false_result));
                }
                if previous {
                    assert!(shown.contains("Previous answer"));
                    assert!(shown.contains("Previous selection"));
                    assert!(shown.contains("Campaign closed 2026-10-23; verdict: met."));
                    assert!(shown.contains("/example/campaigns.md:12"));
                } else {
                    assert!(!shown.contains("Previous answer"));
                    assert!(shown.contains("No selection"));
                }
                assert!(!finished.load(Ordering::SeqCst));
                if let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") {
                    let variant = if previous { "" } else { "-first" };
                    std::fs::write(
                        std::path::Path::new(&out).join(format!("loading{variant}-{w}x{h}.txt")),
                        shown,
                    )
                    .unwrap();
                }
            }
            drop(release);
            app.memory
                .dispatch(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            assert!(app.memory.pending.is_none());
            assert!(finished.load(Ordering::SeqCst));
            assert_eq!(
                serde_json::to_value(&app.memory.source).unwrap(),
                source_before
            );
            assert_eq!(
                serde_json::to_value(&app.memory.answer).unwrap(),
                answer_before
            );
            assert_eq!(app.memory.answer_previous, previous);
        }
    }
    #[test]
    fn l04_loading_completion_replaces_previous_snapshot_and_clears_label() {
        let mut view = campaign();
        view.answer_previous = true;
        let mut next = view.answer.clone().unwrap();
        next.asked = "new checkpoint question".into();
        view.question = next.asked.clone();
        view.pending = Some(Pending::start(move || Ok(next)));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !view.poll() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(!view.answer_previous);
        assert!(view.source.is_none());
        assert_eq!(
            view.answer.as_ref().unwrap().asked,
            "new checkpoint question"
        );
    }
    fn finish_planted_read(view: &mut View) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !view.poll() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    fn read_state_fixture(dir: &std::path::Path, variant: &str) -> View {
        use lorengine::query_stores::{self, CallerIdentity, Sources, SpokenSide};
        std::fs::create_dir_all(dir).unwrap();
        let sources = Sources::under_home(dir);
        let folder = dir.join("stores");
        if matches!(variant, "no-matches" | "error") {
            let campaign = sources.runs.join("lorengine/2026-10-23_checkpoint");
            std::fs::create_dir_all(&campaign).unwrap();
            std::fs::write(campaign.join("OUTCOME.md"), "# Lorengine checkpoint\n\n## Outcome\nFinite checkpoint evidence stays attributed.\n").unwrap();
        }
        if matches!(variant, "no-matches" | "empty" | "error") {
            query_stores::update(&folder, &sources, &[StoreKind::Campaigns]).unwrap();
        }
        if variant == "unavailable" {
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                StoreKind::Campaigns.file(&folder),
                "PLANTED_SECRET_ERROR_BODY: not a database",
            )
            .unwrap();
        }
        let previous = matches!(variant, "error" | "unavailable" | "not-built-previous");
        let mut view = if previous { campaign() } else { picker() };
        view.session = Some(Session::fixture(
            folder,
            SpokenSide {
                identity: CallerIdentity::Worker,
                allowed: false,
                reason: "planted worker".into(),
            },
        ));
        view.checked = vec![StoreKind::Campaigns];
        view.selection_explicit = true;
        view.filters.from = "2026-10-01".into();
        view.filters.to = "2026-10-31".into();
        view.filters.kind = "campaign".into();
        let request = AskRequest {
            question: if variant == "no-matches" {
                "unmatched zqxv".into()
            } else {
                "checkpoint update".into()
            },
            stores: vec![StoreKind::Campaigns],
            from: Some(view.filters.from.clone()),
            to: Some(view.filters.to.clone()),
            kind: Some("campaign".into()),
            limit: 40,
            today: lorengine::query_stores::text::parse_iso("2026-10-25"),
            ..Default::default()
        };
        view.question = request.question.clone();
        view.request = Some(request.clone());
        view.answer_previous = previous;
        view.focus = Pane::Results;
        let session = view.session.clone().unwrap();
        view.pending = Some(Pending::start(move || session.ask(&request)));
        if variant == "error" {
            view.pending = None;
            view.pending = Some(Pending::start(|| {
                Err(lorengine::Error::Protocol(
                    "PLANTED_SECRET_ERROR_BODY /private/fixture/path".into(),
                ))
            }));
        }
        finish_planted_read(&mut view);
        view
    }
    #[test]
    fn l04_remaining_read_states_capture_core_metadata_and_sanitized_failures() {
        use super::super::notice::Notice;
        let dir = tempfile::tempdir().unwrap();
        let variants = [
            ("no-matches", Notice::NoMatches),
            ("empty", Notice::Empty),
            ("not-built", Notice::NotBuilt),
            ("error", Notice::ReadError),
            ("unavailable", Notice::Unavailable),
            ("not-built-previous", Notice::NotBuilt),
        ];
        for (variant, expected) in variants {
            let root = dir.path().join(variant);
            let mut app = App::open(&root, &lorengine::config::Config::default(), None);
            app.root = "/example/project".into();
            app.memory_active = true;
            app.memory = read_state_fixture(&root, variant);
            assert_eq!(app.memory.notice, Some(expected), "{variant}");
            let previous = matches!(variant, "error" | "unavailable" | "not-built-previous");
            assert_eq!(app.memory.answer_previous, previous);
            for (w, h) in [(160, 48), (100, 30)] {
                app.memory.answer_scroll.set(0);
                app.memory.last_selected.set(None);
                let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
                terminal
                    .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
                    .unwrap();
                let buffer = terminal.backend().buffer();
                let shown = (0..h)
                    .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>() + "\n")
                    .collect::<String>();
                assert_eq!(shown.matches(expected.title()).count(), 1, "{variant}");
                assert!(!shown.contains("selected 0"), "{variant}");
                for secret in [
                    "PLANTED_SECRET_ERROR_BODY",
                    "/private/fixture/path",
                    "query store:",
                    "panic",
                    "voice",
                ] {
                    assert!(!shown.contains(secret), "{variant}: {secret}");
                }
                assert!(shown.contains("2026-10-01"));
                assert!(shown.contains("2026-10-31"));
                if previous {
                    assert!(shown.contains("Previous answer"));
                    assert!(shown.contains("Campaign closed 2026-10-23; verdict: met."));
                }
                if matches!(
                    expected,
                    Notice::NotBuilt | Notice::Unavailable | Notice::ReadError
                ) {
                    assert!(!shown.contains("0 shown"));
                    assert!(!shown.contains("0 matches"));
                } else {
                    assert!(shown.contains("0 shown / 0 matches"));
                }
                if let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") {
                    std::fs::write(
                        std::path::Path::new(&out).join(format!("state-{variant}-{w}x{h}.txt")),
                        shown,
                    )
                    .unwrap();
                }
            }
            if variant.starts_with("not-built") {
                assert!(
                    !root.join("stores").exists(),
                    "a read created an absent store"
                );
            }
        }
    }
    #[test]
    fn l04_error_retry_preserves_request_and_health_read_does_not_submit_query() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let dir = tempfile::tempdir().unwrap();
        let mut view = read_state_fixture(dir.path(), "error");
        let before = view.request.clone().unwrap();
        let store = StoreKind::Campaigns.file(&dir.path().join("stores"));
        let bytes = std::fs::read(&store).unwrap();
        view.focus = Pane::Job;
        view.dispatch(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        assert!(view.pending.is_none());
        view.focus = Pane::Results;
        view.dispatch(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        assert!(view.pending.is_some());
        let after = view.request.as_ref().unwrap();
        assert_eq!(after.question, before.question);
        assert_eq!(after.stores, before.stores);
        assert_eq!(after.from, before.from);
        assert_eq!(after.to, before.to);
        assert_eq!(after.kind, before.kind);
        assert_eq!(after.limit, 40);
        assert_eq!(after.today, before.today);
        view.drain();
        assert_eq!(
            std::fs::read(&store).unwrap(),
            bytes,
            "a retry wrote the store"
        );
    }
    #[test]
    fn l04_unavailable_private_state_clears_previous_buffers_without_private_metadata() {
        use lorengine::query_stores::{CallerIdentity, SpokenSide};
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("stores");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("voice.sqlite"),
            "PRIVATE_SENTINEL: corrupt private store",
        )
        .unwrap();
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        app.root = "/example/project".into();
        app.memory_active = true;
        app.memory = mixed(true);
        app.memory.session = Some(Session::fixture(
            folder,
            SpokenSide {
                identity: CallerIdentity::Own,
                allowed: true,
                reason: "planted prior own".into(),
            },
        ));
        app.memory.reauthorize();
        assert!(!app.memory.session.as_ref().unwrap().side.allowed);
        assert!(app.memory.answer.is_none());
        assert!(app.memory.source.is_none());
        assert!(app.memory.question.is_empty());
        for (w, h) in [(160, 48), (100, 30)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let shown = (0..h)
                .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>() + "\n")
                .collect::<String>();
            assert!(shown.contains("Private sources unavailable in this session"));
            for secret in [
                "voice",
                "PRIVATE_SENTINEL",
                "Example note",
                "0 shown",
                "0 matches",
            ] {
                assert!(!shown.contains(secret));
            }
            if let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") {
                std::fs::write(
                    std::path::Path::new(&out)
                        .join(format!("state-private-unavailable-{w}x{h}.txt")),
                    shown,
                )
                .unwrap();
            }
        }
    }
    #[test]
    fn l04_unavailable_context_retry_recovers_without_losing_question_or_creating_store() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("fixture.toml");
        std::fs::write(&config, "malformed = = config").unwrap();
        let mut view = View::default();
        view.open(dir.path(), Some(&config));
        assert!(view.session.is_none());
        assert_eq!(view.notice, Some(super::super::notice::Notice::Unavailable));
        view.begin_ask();
        for c in "checkpoint update".chars() {
            view.input.as_mut().unwrap().insert(c);
        }
        view.dispatch(key(KeyCode::Enter));
        assert_eq!(view.question, "checkpoint update");
        assert!(view.request.is_some());
        assert!(view.pending.is_none());
        let state = dir.path().join("state");
        std::fs::write(
            &config,
            format!("[indexing]\nstate_root = {:?}\n", state.to_string_lossy()),
        )
        .unwrap();
        view.dispatch(key(KeyCode::Char('r')));
        assert!(view.session.is_some());
        assert!(view.pending.is_some());
        finish_planted_read(&mut view);
        assert_eq!(view.question, "checkpoint update");
        assert_eq!(view.notice, Some(super::super::notice::Notice::NotBuilt));
        assert!(!state.exists());
    }
    #[test]
    fn l04_answer_text_wraps_whole_words_at_100_and_80_columns() {
        let long = "x".repeat(70);
        let excerpt = format!(
            "Campaign closed 2026-10-23 after the verdict recorded every attributed passage alongside its original evidence {long} end."
        );
        for (w, h) in [(100, 30), (80, 24)] {
            let mut app = App::open(
                tempfile::tempdir().unwrap().path(),
                &lorengine::config::Config::default(),
                None,
            );
            app.root = "/example/project".into();
            app.memory_active = true;
            app.memory = campaign();
            let hit = &mut app.memory.answer.as_mut().unwrap().hits[0];
            hit.excerpt = excerpt.clone();
            hit.passage.reference = "vasm/2026-10-23_companion_stages_with_a_long_reference".into();
            app.memory.focus = Pane::Results;
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            // Pane 4's interior: right of the 40-column sidebar, inside its border.
            let rows: Vec<String> = (2..17)
                .map(|y| {
                    (41..w - 1)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                        .trim_end()
                        .to_string()
                })
                .collect();
            let body: Vec<&str> = rows.iter().map(|r| r.trim_start()).collect();
            let joined = body.join(" ");
            for word in excerpt.split_whitespace().filter(|word| word.len() < 30) {
                assert!(
                    body.iter()
                        .any(|row| row.split_whitespace().any(|t| t == word)),
                    "{w}x{h}: {word} split across rows: {rows:#?}"
                );
            }
            assert!(
                !body
                    .iter()
                    .any(|row| row.split_whitespace().any(|t| t == long)),
                "{w}x{h}: overlong word must break at the width"
            );
            assert!(
                joined.replace(' ', "").contains(&long),
                "{w}x{h}: overlong word lost"
            );
            assert!(body
                .iter()
                .any(|row| row.contains("/example/campaigns.md:12")));
        }
    }
    #[test]
    fn l04_source_text_wraps_whole_words_exactly_at_100_and_80_columns() {
        let long = "y".repeat(70);
        let line12 = format!(
            "  Campaign closed 2026-10-23 after the verdict  recorded every attributed passage alongside its evidence {long} end."
        );
        let text = format!("{line12}\nThe source remains available.");
        for (w, h) in [(100, 48), (80, 48)] {
            let mut app = App::open(
                tempfile::tempdir().unwrap().path(),
                &lorengine::config::Config::default(),
                None,
            );
            app.root = "/example/project".into();
            app.memory_active = true;
            app.memory = campaign();
            app.memory.source = Some(projected(
                &text,
                lorengine::query_stores::SourceLocation::Lines { start: 12, end: 13 },
            ));
            app.memory.source_scroll.set(0);
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| ui::draw(f, &app, &super::super::super::theme::fallback()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            // Pane 5's interior, right of the 40-column sidebar.
            let rows: Vec<String> = (19..h - 2)
                .map(|y| {
                    (41..w - 1)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect();
            let first = rows
                .iter()
                .position(|r| r.starts_with("> 12  "))
                .unwrap_or_else(|| panic!("{w}x{h}: numbered row missing: {rows:#?}"));
            let next = rows
                .iter()
                .position(|r| r.starts_with("  13  "))
                .expect("second line numbered on its own first row");
            let gutter = "> 12  ".len();
            let mut joined = String::new();
            for (k, row) in rows[first..next].iter().enumerate() {
                let (lead, body) = row.split_at(gutter);
                if k > 0 {
                    assert_eq!(
                        lead,
                        " ".repeat(gutter),
                        "{w}x{h}: continuation not indented"
                    );
                }
                joined.push_str(body);
            }
            // Display rows carry the line's characters; row padding is the only addition.
            let visible = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
            assert_eq!(
                visible(&joined),
                visible(&line12),
                "{w}x{h}: characters changed"
            );
            for row in &rows[first..next] {
                let body = &row[gutter..];
                for token in body.split_whitespace() {
                    assert!(
                        line12.split_whitespace().any(|word| word == token) || long.contains(token),
                        "{w}x{h}: {token} is a broken word: {rows:#?}"
                    );
                }
            }
            assert!(
                !rows.iter().any(|r| r.split_whitespace().any(|t| t == long)),
                "{w}x{h}: overlong word must break at the width"
            );
        }
        let pieces = super::super::answers::wrap_exact(&line12, 30);
        assert_eq!(pieces.concat(), line12, "wrap is display only");
    }

    mod planted {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/planted_home.rs"
        ));
    }

    fn key(code: crossterm::event::KeyCode) -> crossterm::event::KeyEvent {
        crossterm::event::KeyEvent::new(code, crossterm::event::KeyModifiers::NONE)
    }

    /// The view as memory mode opens it over a planted home, for the given caller.
    fn t04_view(home: &planted::Home, identity: lorengine::query_stores::CallerIdentity) -> View {
        let session = Session::fixture(
            home.stores(),
            lorengine::query_stores::SpokenSide {
                identity,
                allowed: identity == lorengine::query_stores::CallerIdentity::Own,
                reason: "planted".into(),
            },
        );
        View {
            caller_label: session.caller_label(),
            stores: session.status().unwrap(),
            checked: session.default_stores(),
            session: Some(session),
            ..Default::default()
        }
    }

    fn ask_typed(view: &mut View, question: &str) {
        view.dispatch(key(crossterm::event::KeyCode::Enter));
        for c in question.chars() {
            view.dispatch(key(crossterm::event::KeyCode::Char(c)));
        }
        view.dispatch(key(crossterm::event::KeyCode::Enter));
        let started = std::time::Instant::now();
        while !view.poll() {
            assert!(started.elapsed().as_secs() < 20, "read did not finish");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn screen(app: &App, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| ui::draw(f, app, &super::super::super::theme::fallback()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..h)
            .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        assert!(rows.iter().all(|row| Line::raw(row).width() == w as usize));
        rows.join("\n") + "\n"
    }

    fn keep(name: &str, shown: &str) {
        if let Some(out) = std::env::var_os("LORENGINE_T04_CAPTURE") {
            std::fs::write(std::path::Path::new(&out).join(name), shown).unwrap();
        }
    }

    #[test]
    fn t04_namespace_picked_asked_opened_and_saved_for_an_agent() {
        let home = planted::home();
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        app.root = "/example/project".into();
        app.memory_active = true;
        app.memory = t04_view(&home, lorengine::query_stores::CallerIdentity::Worker);
        // The picker lists every permitted collection, the namespace first; voice never for a worker.
        assert_eq!(
            app.memory.listed_stores(),
            vec![
                StoreKind::Namespace,
                StoreKind::Campaigns,
                StoreKind::Decisions,
                StoreKind::Sessions
            ]
        );
        for (w, h) in [(160, 48), (100, 30)] {
            let shown = screen(&app, w, h);
            assert!(shown.contains("[ ] namespace"), "{shown}");
            assert!(shown.contains("[ ] sessions"));
            assert!(!shown.contains("voice"));
            keep(&format!("t04-picker-{w}x{h}.txt"), &shown);
        }
        // Enter on the namespace with no selection made asks it alone.
        app.memory.focus = Pane::State;
        ask_typed(
            &mut app.memory,
            "Soliton Mobile calendar screen specification",
        );
        assert_eq!(app.memory.checked, vec![StoreKind::Namespace]);
        let answer = app.memory.answer.as_ref().unwrap();
        assert_eq!(answer.interpretation.stores, vec![StoreKind::Namespace]);
        assert!(!answer.hits.is_empty());
        let spec = home.spec().display().to_string();
        for (w, h) in [(160, 48), (100, 30)] {
            let shown = screen(&app, w, h);
            assert!(shown.contains("namespace · document"), "{shown}");
            assert!(shown.contains("author not recorded · matched"), "{shown}");
            assert!(shown.contains("md:3–5"), "{shown}");
            keep(&format!("t04-namespace-answers-{w}x{h}.txt"), &shown);
        }
        app.memory.dispatch(key(crossterm::event::KeyCode::Enter));
        let source = app.memory.source.as_ref().expect("source opened in place");
        assert_eq!(
            source.comparison,
            lorengine::query_stores::SourceComparison::Same
        );
        for (w, h) in [(160, 48), (100, 30)] {
            let shown = screen(&app, w, h);
            assert!(shown.contains("Source comparison Same"), "{shown}");
            assert!(shown.contains("Day, Three Days, Week"), "{shown}");
            keep(&format!("t04-namespace-source-{w}x{h}.txt"), &shown);
        }
        app.memory
            .dispatch(key(crossterm::event::KeyCode::Char('s')));
        let saved = app.memory.saved.clone().expect("saved for an agent");
        assert!(saved.starts_with(home.path().join(".lorengine/handoff")));
        let file = std::fs::read_to_string(&saved).unwrap();
        assert!(file.contains(&format!("- Source: {spec}:3")), "{file}");
        for (w, h) in [(160, 48), (100, 30)] {
            let shown = screen(&app, w, h);
            assert!(shown.contains("Saved for an agent: "), "{shown}");
            assert!(shown.contains("handoff/"), "{shown}");
            assert!(shown.contains("Saved for an agent · /"), "{shown}");
            assert!(shown.contains("q quit"), "{shown}");
            keep(&format!("t04-saved-{w}x{h}.txt"), &shown);
        }
        // Nothing is saved before an answer is on screen.
        let mut fresh = t04_view(&home, lorengine::query_stores::CallerIdentity::Worker);
        fresh.dispatch(key(crossterm::event::KeyCode::Char('s')));
        assert!(fresh.saved.is_none());
        assert_eq!(fresh.message, "Nothing to save: ask first");
    }

    #[test]
    fn t04_sessions_answer_with_origin_and_none_of_his_words() {
        // Every read re-resolves the caller from this process (a worker here), so his own side is
        // proven in the core's caller matrix and on his seat; these are the closed callers.
        let home = planted::home();
        let dir = tempfile::tempdir().unwrap();
        for who in [
            lorengine::query_stores::CallerIdentity::Worker,
            lorengine::query_stores::CallerIdentity::Unknown,
        ] {
            let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
            app.root = "/example/project".into();
            app.memory_active = true;
            app.memory = t04_view(&home, who);
            let sessions = app
                .memory
                .listed_stores()
                .iter()
                .position(|s| *s == StoreKind::Sessions)
                .unwrap();
            app.memory.cursor = sessions;
            app.memory.focus = Pane::State;
            ask_typed(&mut app.memory, "mobile screen calendar wish");
            assert_eq!(app.memory.checked, vec![StoreKind::Sessions]);
            let label = format!("{who:?}").to_lowercase();
            for (w, h) in [(160, 48), (100, 30)] {
                let shown = screen(&app, w, h);
                assert!(shown.contains("sessions · reference"), "{shown}");
                assert!(shown.contains("by an assistant"), "{shown}");
                // OD-2026-10-29-03: a worker's reference carries no transcript path and no
                // reopen command; its session, record, campaign and agent words remain.
                assert!(!shown.contains("--resume"), "{label} {shown}");
                assert!(!shown.contains(".jsonl"), "{label} {shown}");
                assert!(shown.contains("session claude:"), "{label} {shown}");
                assert!(!shown.contains("zebrafinch"), "{label} {shown}");
                keep(&format!("t04-sessions-answers-{label}-{w}x{h}.txt"), &shown);
            }
            let answer = app.memory.answer.as_ref().unwrap();
            let reference = answer
                .hits
                .iter()
                .position(|h| h.passage.kind == "reference")
                .unwrap();
            app.memory.selected = reference;
            app.memory.focus = Pane::Results;
            app.memory.dispatch(key(crossterm::event::KeyCode::Enter));
            let text = app.memory.source.as_ref().unwrap().text.clone().unwrap();
            assert!(text.contains(planted::AGENT));
            for (w, h) in [(160, 48), (100, 30)] {
                let shown = screen(&app, w, h);
                assert!(shown.contains("Claude Code session"), "{shown}");
                assert!(
                    !shown.contains("Transcript:") && !shown.contains("Reopen:"),
                    "{shown}"
                );
                keep(&format!("t04-sessions-source-{label}-{w}x{h}.txt"), &shown);
            }
            app.memory
                .dispatch(key(crossterm::event::KeyCode::Char('s')));
            let file = std::fs::read_to_string(app.memory.saved.as_ref().unwrap()).unwrap();
            assert!(!file.contains("zebrafinch"), "{label}: {file}");
            assert!(
                !file.contains("--resume") && !file.contains(".jsonl"),
                "{label}: {file}"
            );
            assert!(file.contains("reference only"), "{label}: {file}");
        }
    }

    /// His real stores, read as this session's own caller, for the case walk's captures.
    #[test]
    #[ignore = "reads the installed stores; run by the T04 case walk with LORENGINE_T04_CAPTURE"]
    fn t04_real_stores_case_walk_captures() {
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
        let question = std::env::var("LORENGINE_T04_QUESTION")
            .unwrap_or_else(|_| "Soliton Mobile screen specification".into());
        let mut app = App::open(&home, &lorengine::config::Config::default(), None);
        app.memory_active = true;
        app.memory.open(&home, None);
        let label = app.memory.caller_label.clone();
        for (w, h) in [(160, 48), (100, 30)] {
            keep(&format!("real-picker-{w}x{h}.txt"), &screen(&app, w, h));
        }
        for store in [StoreKind::Namespace, StoreKind::Sessions] {
            let mut view = std::mem::take(&mut app.memory);
            view.selection_explicit = false;
            view.cursor = view
                .listed_stores()
                .iter()
                .position(|s| *s == store)
                .unwrap();
            view.focus = Pane::State;
            let asked = match (store, std::env::var("LORENGINE_T04_SESSIONS_QUESTION")) {
                (StoreKind::Sessions, Ok(other)) => other,
                _ => question.clone(),
            };
            ask_typed(&mut view, &asked);
            app.memory = view;
            let name = store.name();
            for (w, h) in [(160, 48), (100, 30)] {
                keep(
                    &format!("real-{name}-answers-{w}x{h}.txt"),
                    &screen(&app, w, h),
                );
            }
            app.memory.focus = Pane::Results;
            app.memory.dispatch(key(crossterm::event::KeyCode::Enter));
            for (w, h) in [(160, 48), (100, 30)] {
                keep(
                    &format!("real-{name}-source-{w}x{h}.txt"),
                    &screen(&app, w, h),
                );
            }
            app.memory
                .dispatch(key(crossterm::event::KeyCode::Char('s')));
            for (w, h) in [(160, 48), (100, 30)] {
                keep(
                    &format!("real-{name}-saved-{w}x{h}.txt"),
                    &screen(&app, w, h),
                );
            }
            if let Some(out) = std::env::var_os("LORENGINE_T04_CAPTURE") {
                std::fs::write(
                    std::path::Path::new(&out).join(format!("real-{name}-handoff-path.txt")),
                    format!(
                        "{}\ncaller {label}\n",
                        app.memory
                            .saved
                            .as_ref()
                            .map_or("none".into(), |p| p.display().to_string())
                    ),
                )
                .unwrap();
            }
            app.memory.checked = app.memory.session.as_ref().unwrap().default_stores();
            app.memory.answer = None;
            app.memory.source = None;
            app.memory.saved = None;
            app.memory.question.clear();
            app.memory.request = None;
        }
    }
}
