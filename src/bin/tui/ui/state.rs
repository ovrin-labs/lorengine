//! ¹ state pane: daemon observation, lock, health (only after `h`), corpus standing, model and
//! rerank standing, endpoint, config source and protocol (DESIGN.md §6). Reads `&App` only.
//!
//! Corpus rows come from the disk observation (`App.observation`, re-read by `r` and the lifecycle
//! actions); the daemon's own words (`health`, `identity`, `queries`, `backend`, `model`, `rerank`)
//! come only from `App.health`, which exists only after `h`.
use super::super::app::{App, DaemonState, Pane};
use super::super::format;
use super::super::theme::Theme;
use super::widgets;
use lorengine::types::{ModelState, RerankState};
use ratatui::{
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

/// Label column plus its separating space.
const LABEL_CELLS: usize = 11;
/// First value column of the two-value rows (`files … chunks …`).
const SECOND_COLUMN: usize = 10;

fn plain(theme: &Theme, value: impl Into<String>) -> Vec<Span<'static>> {
    vec![Span::styled(value.into(), widgets::text(theme))]
}

fn muted(theme: &Theme, value: impl Into<String>) -> Vec<Span<'static>> {
    vec![Span::styled(value.into(), widgets::muted(theme))]
}

/// `<chip> <phrase>` in one colour.
fn chip(glyph: char, phrase: impl Into<String>, color: Color) -> Vec<Span<'static>> {
    let style = Style::default().fg(color);
    vec![
        Span::styled(glyph.to_string(), style),
        Span::styled(format!(" {}", phrase.into()), style),
    ]
}

/// Two values on one row: `value      label value`.
fn pair<'a>(theme: &Theme, first: String, label: &str, second: Vec<Span<'a>>) -> Vec<Span<'a>> {
    let mut spans = vec![
        Span::styled(format!("{first:<SECOND_COLUMN$}"), widgets::text(theme)),
        Span::styled(format!("{label} "), widgets::dim(theme)),
    ];
    spans.extend(second);
    spans
}

fn daemon_row(app: &App, theme: &Theme) -> Vec<Span<'static>> {
    let seen = &app.observation;
    match seen.daemon {
        DaemonState::Absent => chip('○', "absent", theme.muted),
        DaemonState::IntentionallyOff => chip(
            '○',
            format!("off · {}", format::safe(&seen.lock.reason)),
            theme.red,
        ),
        DaemonState::SocketPresent => chip('◐', "socket present", theme.orange),
        DaemonState::Degraded => {
            let class = seen.error.as_ref().map_or("unknown", |e| e.class.as_str());
            chip('✕', format!("degraded · {class}"), theme.red)
        }
    }
}

fn lock_row(app: &App, theme: &Theme) -> Vec<Span<'static>> {
    let lock = &app.observation.lock;
    if lock.locked {
        chip(
            '●',
            format!(
                "locked · {} · {}",
                format::safe(&lock.reason),
                format::safe(&lock.source)
            ),
            theme.red,
        )
    } else {
        muted(theme, "open")
    }
}

fn health_row(app: &App, theme: &Theme) -> Vec<Span<'static>> {
    match &app.health {
        None => muted(theme, "not requested"),
        Some(view) => chip(
            '●',
            format!(
                "running · up {}",
                format::duration(view.health.uptime_seconds)
            ),
            theme.green,
        ),
    }
}

fn model_row(app: &App, theme: &Theme) -> Vec<Span<'static>> {
    let Some(model) = app
        .health
        .as_ref()
        .and_then(|v| v.health.model_status.as_ref())
    else {
        return muted(theme, "—");
    };
    let d = model.dimensions;
    match model.state {
        ModelState::Ready => chip('●', format!("ready · {d} d"), theme.green),
        ModelState::Bootstrap => chip('◐', format!("bootstrap · {d} d"), theme.orange),
        ModelState::Unverified => chip('◐', format!("unverified · {d} d"), theme.orange),
        ModelState::Blocked => chip('✕', format!("blocked · {d} d"), theme.red),
    }
}

fn rerank_row(app: &App, theme: &Theme) -> Vec<Span<'static>> {
    let Some(rerank) = app
        .health
        .as_ref()
        .and_then(|v| v.health.rerank_status.as_ref())
    else {
        return muted(theme, "—");
    };
    match rerank.state {
        RerankState::Off => muted(theme, "off"),
        RerankState::Unverified => chip('◐', "unverified", theme.orange),
        RerankState::Active => chip('●', format!("active · depth {}", rerank.depth), theme.green),
        RerankState::Degraded => chip('◐', "degraded", theme.orange),
        RerankState::Blocked => chip('✕', "blocked", theme.red),
    }
}

/// The rows of the pane for one width class, in DESIGN.md §6 order.
pub fn rows(app: &App, theme: &Theme, wide: bool) -> Vec<(&'static str, Vec<Span<'static>>)> {
    let corpus = &app.observation.corpus;
    let health = app.health.as_ref().map(|v| &v.health);
    let mut out: Vec<(&'static str, Vec<Span<'static>>)> = Vec::with_capacity(20);
    out.push(("daemon", daemon_row(app, theme)));
    out.push(("lock", lock_row(app, theme)));
    out.push(("health", health_row(app, theme)));
    if wide {
        if let Some(h) = health {
            out.push(("identity", plain(theme, format::safe(&h.daemon_identity))));
            let errors_style = if h.error_count > 0 {
                Style::default().fg(theme.orange)
            } else {
                widgets::text(theme)
            };
            let errors = vec![Span::styled(format::count(h.error_count), errors_style)];
            out.push((
                "queries",
                pair(theme, format::count(h.query_count), "errors", errors),
            ));
        }
    }
    out.push((
        "queryable",
        if corpus.queryable {
            vec![Span::styled("yes", Style::default().fg(theme.green))]
        } else {
            muted(theme, "no")
        },
    ));
    let pipeline = format::safe(&corpus.pipeline_status);
    out.push((
        "pipeline",
        match pipeline.as_str() {
            "empty" => muted(theme, pipeline),
            "ready" => vec![Span::styled(pipeline, Style::default().fg(theme.green))],
            "busy" => vec![Span::styled(pipeline, Style::default().fg(theme.orange))],
            "building" => {
                let progress = corpus.build.as_ref().map_or_else(String::new, |b| {
                    format!(
                        " {}/{} files",
                        format::count(b.committed_files),
                        format::count(b.planned_files)
                    )
                });
                vec![Span::styled(
                    format!("{pipeline}{progress}"),
                    Style::default().fg(theme.orange),
                )]
            }
            _ => plain(theme, pipeline),
        },
    ));
    let freshness = format::safe(&app.observation.freshness);
    out.push((
        "freshness",
        if freshness == "unknown" {
            muted(theme, freshness)
        } else {
            plain(theme, freshness)
        },
    ));
    out.push((
        "generation",
        match &corpus.generation_id {
            None => muted(theme, "none"),
            Some(id) if wide => plain(theme, format::safe(id)),
            Some(id) => plain(theme, format::short_id(&format::safe(id))),
        },
    ));
    out.push((
        "files",
        pair(
            theme,
            format::count(corpus.file_count),
            "chunks",
            plain(theme, format::count(corpus.chunk_count)),
        ),
    ));
    out.push((
        "embeddings",
        pair(
            theme,
            format::count(corpus.embedding_count),
            "store ",
            plain(theme, format::bytes(corpus.storage_bytes)),
        ),
    ));
    let indexed = format::local_stamp(corpus.last_indexed_at_unix_ms);
    out.push((
        "indexed",
        if indexed == "—" {
            muted(theme, indexed)
        } else {
            plain(theme, indexed)
        },
    ));
    if wide {
        if let Some(h) = health {
            out.push(("backend", plain(theme, format::safe(&h.embedding_backend))));
        }
    }
    out.push(("model", model_row(app, theme)));
    if let Some(model) = health.and_then(|h| h.model_status.as_ref()) {
        out.push(("model id", plain(theme, format::safe(&model.identity))));
    }
    out.push(("rerank", rerank_row(app, theme)));
    out.push((
        "endpoint",
        plain(
            theme,
            format::rel_path(&app.observation.endpoint, &app.root),
        ),
    ));
    out.push((
        "config",
        match &app.config_source {
            Some(path) => plain(theme, format::rel_path(path, &app.root)),
            None => muted(theme, "defaults"),
        },
    ));
    if wide {
        out.push((
            "protocol",
            plain(theme, format!("v{}", app.observation.protocol_version)),
        ));
    }
    out
}

pub fn draw(f: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let focused = app.focus == Pane::State;
    let block = widgets::pane_block(theme, Pane::State, focused, vec![], None);
    let inner = block.inner(area);
    let wide = super::is_wide(f.area());
    let value_width = (inner.width as usize).saturating_sub(LABEL_CELLS);
    let mut lines: Vec<Line> = Vec::new();
    for (label, value) in rows(app, theme, wide) {
        // DESIGN §3: wide mode shows the full generation id; wrap it onto a second row when it
        // does not fit the value column.
        let id = match (wide, label, app.observation.corpus.generation_id.as_deref()) {
            (true, "generation", Some(id)) => Some(format::safe(id)),
            _ => None,
        };
        match id.filter(|id| value_width > 0 && id.chars().count() > value_width) {
            Some(id) => {
                let first: String = id.chars().take(value_width).collect();
                let rest: String = id.chars().skip(value_width).take(value_width).collect();
                lines.push(widgets::kv(theme, label, plain(theme, first)));
                lines.push(Line::from(vec![
                    Span::raw(" ".repeat(LABEL_CELLS)),
                    Span::styled(rest, widgets::text(theme)),
                ]));
            }
            None => lines.push(widgets::kv(
                theme,
                label,
                super::shell::fit_spans(value, value_width),
            )),
        }
    }
    let max_scroll = lines.len().saturating_sub(inner.height as usize);
    let skip = app.state_scroll.min(max_scroll);
    let visible: Vec<Line> = lines.into_iter().skip(skip).collect();
    f.render_widget(Paragraph::new(visible).block(block), area);
}

/// `App` fixtures and screen helpers shared by the T02 snapshot tests (shell, state, help).
#[cfg(test)]
pub(crate) mod fixtures {
    use super::super::super::app::{App, DaemonState, HealthView, Input, Mode, Pane};
    use super::super::super::ipc::{ErrorKind, UiError};
    use super::super::super::theme;
    use super::super::draw;
    use lorengine::config::Config;
    use lorengine::types::{
        HealthInfo, ModelState, ModelStatus, RerankState, RerankStatus, StatusInfo,
    };
    use ratatui::{backend::TestBackend, Terminal};
    use std::time::SystemTime;
    use tempfile::TempDir;

    pub const NARROW: (u16, u16) = (120, 40);
    pub const WIDE: (u16, u16) = (220, 55);

    pub fn terminal(w: u16, h: u16) -> Terminal<TestBackend> {
        Terminal::new(TestBackend::new(w, h)).unwrap()
    }

    /// Draw one frame with the Omarchy fixture theme and return the cells as text, one row per line.
    pub fn screen(terminal: &mut Terminal<TestBackend>, app: &App) -> String {
        let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/tui/colors.toml");
        let theme = theme::parse(&fixture).unwrap_or_else(theme::fallback);
        terminal.draw(|f| draw(f, app, &theme)).unwrap();
        let buffer = terminal.backend().buffer();
        let width = buffer.area.width as usize;
        buffer
            .content
            .chunks(width)
            .map(|cells| cells.iter().map(|c| c.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The DESIGN.md §13 raw-output checks: no JSON braces, no `null`, no quoted state words.
    pub fn assert_no_raw_output(shown: &str) {
        for bad in [
            "null",
            "{\"",
            "\"absent\"",
            "\"unknown\"",
            "\"socket_present\"",
            "\"intentionally_off\"",
            "explicitly",
            "observes",
            "resolves",
            "acknowledgement",
        ] {
            assert!(
                !shown.contains(bad),
                "rendered text contains {bad:?}:\n{shown}"
            );
        }
    }

    pub fn absent() -> (TempDir, App) {
        let dir = tempfile::tempdir().unwrap();
        let app = App::open(dir.path(), &Config::default(), None);
        (dir, app)
    }

    pub fn status() -> StatusInfo {
        StatusInfo {
            generation_id: Some("9f3c21ab7e0d4c5a8b2f1e6d3a9c0b47".into()),
            file_count: 14,
            chunk_count: 212,
            embedding_count: 212,
            storage_bytes: 1_363_149,
            queryable: true,
            pipeline_status: "ready".into(),
            build: None,
            last_indexed_at_unix_ms: 1_790_890_421_000,
            active_job: None,
        }
    }

    pub fn health_info() -> HealthInfo {
        HealthInfo {
            daemon_identity: "lorengd 3597651 · start 1790890421".into(),
            endpoint: ".lorengine/t02.sock".into(),
            uptime_seconds: 724,
            query_count: 3,
            error_count: 0,
            pipeline_status: "ready".into(),
            embedding_backend: "command".into(),
            model_status: Some(ModelStatus {
                schema_version: 1,
                backend: "command".into(),
                identity: "qwen3-embedding-0.6b-q8_0".into(),
                dimensions: 1024,
                state: ModelState::Unverified,
                model_path: None,
                model_blake3: None,
                tool_path: None,
                tool_blake3: None,
                tokenizer_identity: None,
                preprocessing_identity: None,
                reasons: vec![],
            }),
            rerank_status: Some(RerankStatus {
                state: RerankState::Off,
                model_id: String::new(),
                depth: 0,
                model_path: None,
                model_blake3: None,
                tool_blake3: None,
                scored: 0,
                reasons: vec![],
            }),
        }
    }

    /// Socket present, corpus admitted, health requested (DESIGN.md §4.2).
    pub fn running() -> (TempDir, App) {
        let (dir, mut app) = absent();
        app.observation.daemon = DaemonState::SocketPresent;
        app.observation.corpus = status();
        app.health = Some(HealthView {
            health: health_info(),
            status: status(),
            requested_at: SystemTime::now(),
        });
        app.config_source = Some(dir.path().join("w6-meta/lorengine.toml"));
        (dir, app)
    }

    /// Operator lock on disk; `App::open` sees it through `client::inspect` (DESIGN.md §4.6).
    pub fn locked() -> (TempDir, App) {
        let dir = tempfile::tempdir().unwrap();
        lorengine::service_state::lock(dir.path(), "TUI operator lock").unwrap();
        let mut app = App::open(dir.path(), &Config::default(), None);
        app.focus = Pane::State;
        (dir, app)
    }

    /// `inspect` itself failed (DESIGN.md §8, last data row).
    pub fn degraded() -> (TempDir, App) {
        let (dir, mut app) = absent();
        app.observation.daemon = DaemonState::Degraded;
        app.observation.error = Some(UiError {
            class: "io".into(),
            text: "lock file unreadable".into(),
            kind: ErrorKind::Other,
        });
        app.focus = Pane::State;
        (dir, app)
    }

    pub fn search(text: &str) -> (TempDir, App) {
        let (dir, mut app) = running();
        let mut input = Input::default();
        for c in text.chars() {
            input.insert(c);
        }
        app.mode = Mode::Search(input);
        (dir, app)
    }

    pub fn help() -> (TempDir, App) {
        let (dir, mut app) = running();
        app.mode = Mode::Help;
        (dir, app)
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::theme::fallback;
    use super::fixtures::*;
    use super::*;

    fn pane_rows(shown: &str) -> Vec<String> {
        // sidebar column of the state pane: rows 2.. until its bottom border
        shown
            .lines()
            .skip(2)
            .take_while(|l| l.starts_with('│'))
            .map(|l| {
                l.chars()
                    .skip(1)
                    .take_while(|c| *c != '│')
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    fn labels(shown: &str) -> Vec<String> {
        pane_rows(shown)
            .iter()
            .map(|r| {
                r.chars()
                    .take(10)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .filter(|l| !l.is_empty())
            .collect()
    }

    #[test]
    fn opening_absent_narrow_and_wide() {
        let (_dir, app) = absent();
        let shown = screen(&mut terminal(NARROW.0, NARROW.1), &app);
        assert_no_raw_output(&shown);
        let rows = pane_rows(&shown);
        assert_eq!(rows[0], "daemon     ○ absent");
        assert_eq!(rows[1], "lock       open");
        assert_eq!(rows[2], "health     not requested");
        assert_eq!(rows[3], "queryable  no");
        assert_eq!(rows[4], "pipeline   empty");
        assert_eq!(rows[5], "freshness  unknown");
        assert_eq!(rows[6], "generation none");
        assert_eq!(rows[7], "files      0         chunks 0");
        assert_eq!(rows[8], "embeddings 0         store  0 B");
        assert_eq!(rows[9], "indexed    —");
        assert_eq!(rows[10], "model      —");
        assert_eq!(rows[11], "rerank     —");
        assert_eq!(rows[12], "endpoint   .lorengine/lorengd.sock");
        assert_eq!(rows[13], "config     defaults");
        let narrow_labels = labels(&shown);
        for hidden in ["identity", "queries", "backend", "protocol"] {
            assert!(
                !narrow_labels.iter().any(|l| l == hidden),
                "{hidden} shown at 120 columns"
            );
        }
        assert_eq!(shown.matches("not requested").count(), 1);
        assert!(shown.contains("┘r inspect└┘h health└"), "{shown}");

        let wide = screen(&mut terminal(WIDE.0, WIDE.1), &app);
        assert_no_raw_output(&wide);
        let wide_labels = labels(&wide);
        assert!(
            wide_labels.iter().any(|l| l == "protocol"),
            "{wide_labels:?}"
        );
        assert!(
            pane_rows(&wide).iter().any(|r| r == "protocol   v1"),
            "{wide}"
        );
        // identity, queries and backend are the daemon's words: absent until `h`
        for hidden in ["identity", "queries", "backend"] {
            assert!(
                !wide_labels.iter().any(|l| l == hidden),
                "{hidden} shown before h"
            );
        }
    }

    #[test]
    fn running_after_h_fills_health_rows_wide_shows_daemon_identity() {
        let (_dir, app) = running();
        let shown = screen(&mut terminal(NARROW.0, NARROW.1), &app);
        assert_no_raw_output(&shown);
        let rows = pane_rows(&shown);
        assert_eq!(rows[0], "daemon     ◐ socket present");
        assert_eq!(rows[2], "health     ● running · up 0:12:04");
        assert_eq!(rows[3], "queryable  yes");
        assert_eq!(rows[4], "pipeline   ready");
        assert_eq!(rows[6], "generation 9f3c21ab");
        assert_eq!(rows[7], "files      14        chunks 212");
        assert_eq!(rows[8], "embeddings 212       store  1.3 MiB");
        assert!(rows[9].starts_with("indexed    2026-10-01 "), "{}", rows[9]);
        assert_eq!(rows[10], "model      ◐ unverified · 1024 d");
        assert_eq!(rows[11], "model id   qwen3-embedding-0.6b-q8_0");
        assert_eq!(rows[12], "rerank     off");
        assert_eq!(rows[14], "config     w6-meta/lorengine.toml");
        assert_eq!(shown.matches("● running").count(), 1);
        let narrow_labels = labels(&shown);
        for hidden in ["identity", "queries", "backend", "protocol"] {
            assert!(
                !narrow_labels.iter().any(|l| l == hidden),
                "{hidden} shown at 120 columns"
            );
        }

        let wide = screen(&mut terminal(WIDE.0, WIDE.1), &app);
        assert_no_raw_output(&wide);
        let rows = pane_rows(&wide);
        assert_eq!(rows[3], "identity   lorengd 3597651 · start 1790890421");
        assert_eq!(rows[4], "queries    3         errors 0");
        assert_eq!(rows[8], "generation 9f3c21ab7e0d4c5a8b2f1e6d3a9c0b47");
        assert_eq!(rows[12], "backend    command");
        assert_eq!(rows[18], "protocol   v1");
        let wide_labels = labels(&wide);
        for shown_label in ["identity", "queries", "backend", "protocol"] {
            assert!(
                wide_labels.iter().any(|l| l == shown_label),
                "{shown_label} missing at 220 columns"
            );
        }
    }

    #[test]
    fn wide_long_generation_id_wraps_in_full() {
        let (_dir, mut app) = running();
        let id = "1790906560745-267c257ce8644965be39d1f0a2b3c4d5";
        app.observation.corpus.generation_id = Some(id.into());
        let shown = screen(&mut terminal(WIDE.0, WIDE.1), &app);
        let sidebar: String = shown
            .lines()
            .map(|l| l.chars().take(48).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        let squeezed: String = sidebar.replace('│', " ").split_whitespace().collect();
        assert!(squeezed.contains(id), "{sidebar}");
    }

    #[test]
    fn locked_off_names_the_lock_and_focus_marks_the_pane() {
        let (_dir, app) = locked();
        let shown = screen(&mut terminal(NARROW.0, NARROW.1), &app);
        assert_no_raw_output(&shown);
        let rows = pane_rows(&shown);
        assert_eq!(rows[0], "daemon     ○ off · TUI operator lock");
        // 38 inner cells: `lock       ` + 27 value cells, cut exactly as the §4.6 frame shows
        assert!(
            rows[1].starts_with("lock       ● locked · TUI operator lo"),
            "{}",
            rows[1]
        );
        assert_eq!(
            rows[1].chars().count(),
            38,
            "lock row fills the pane and is cut with …: {}",
            rows[1]
        );
        assert!(rows[1].ends_with('…'), "{}", rows[1]);
        assert!(shown.contains("▸¹state"), "focused frame marker missing");
        let bottom = shown.lines().last().unwrap();
        assert!(
            bottom.starts_with(" ○ opened · locked off · TUI operator lock"),
            "{bottom}"
        );
        let wide = screen(&mut terminal(WIDE.0, WIDE.1), &app);
        assert!(
            pane_rows(&wide)[1].ends_with("● locked · TUI operator lock · pro…"),
            "{wide}"
        );
    }

    #[test]
    fn degraded_inspect_names_the_class() {
        let (_dir, app) = degraded();
        for (w, h) in [NARROW, WIDE] {
            let shown = screen(&mut terminal(w, h), &app);
            assert_no_raw_output(&shown);
            let rows = pane_rows(&shown);
            assert_eq!(rows[0], "daemon     ✕ degraded · io");
            assert_eq!(rows[2], "health     not requested");
            assert!(
                !shown.contains("lock file unreadable"),
                "the inspect error text is not a pane value"
            );
        }
    }

    #[test]
    fn state_scroll_offset_is_clamped_to_the_content() {
        // at 120×40 and 220×55 every row fits, so the offset only matters on a short terminal
        let (_dir, mut app) = running();
        let shown = screen(&mut terminal(NARROW.0, NARROW.1), &app);
        assert_eq!(
            pane_rows(&shown).len(),
            15,
            "all fifteen narrow rows fit at 120×40"
        );
        app.state_scroll = 3;
        let shown = screen(&mut terminal(NARROW.0, NARROW.1), &app);
        assert_eq!(
            pane_rows(&shown)[0],
            "daemon     ◐ socket present",
            "nothing to scroll when the rows fit"
        );
        let shown = screen(&mut terminal(100, 24), &app);
        let rows = pane_rows(&shown);
        assert_eq!(rows[0], "queryable  yes", "{rows:?}");
        app.state_scroll = 40;
        let shown = screen(&mut terminal(100, 24), &app);
        let rows = pane_rows(&shown);
        assert_eq!(
            rows.last().unwrap(),
            "config     w6-meta/lorengine.toml",
            "clamped to the last row: {rows:?}"
        );
        assert!(
            rows[0].starts_with("freshness") || rows[0].starts_with("generation"),
            "{rows:?}"
        );
    }

    #[test]
    fn row_colours_follow_the_state_vocabulary() {
        let theme = fallback();
        let (_dir, app) = running();
        let table = rows(&app, &theme, true);
        let find = |label: &str| {
            table
                .iter()
                .find(|(l, _)| *l == label)
                .map(|(_, v)| v.clone())
                .unwrap()
        };
        assert_eq!(find("daemon")[0].style.fg, Some(theme.orange));
        assert_eq!(find("health")[0].style.fg, Some(theme.green));
        assert_eq!(find("queryable")[0].style.fg, Some(theme.green));
        assert_eq!(find("model")[0].style.fg, Some(theme.orange));
        assert_eq!(find("rerank")[0].style.fg, Some(theme.muted));
        let (_dir, app) = locked();
        let table = rows(&app, &theme, false);
        let find = |label: &str| {
            table
                .iter()
                .find(|(l, _)| *l == label)
                .map(|(_, v)| v.clone())
                .unwrap()
        };
        assert_eq!(find("daemon")[0].style.fg, Some(theme.red));
        assert_eq!(find("lock")[0].style.fg, Some(theme.red));
        assert_eq!(find("health")[0].style.fg, Some(theme.muted));
    }
}
