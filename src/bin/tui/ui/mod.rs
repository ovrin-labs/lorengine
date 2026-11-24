//! Layout and z-order: panes, then bars, then the overlay. Pane modules only read `&App`.
use super::app::{App, Mode};
use super::theme::Theme;
use ratatui::{
    layout::{Alignment, Constraint, Layout as Split, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
    Frame,
};

pub mod confirm;
pub mod help;
pub mod jobs;
pub mod plan;
pub mod query;
pub mod results;
pub mod shell;
pub mod source;
pub mod state;
pub mod widgets;

pub const MIN_WIDTH: u16 = 80;
pub const MIN_HEIGHT: u16 = 24;
/// Terminals at least this wide use the wide layout.
pub const WIDE_COLUMNS: u16 = 160;

/// Screen regions for one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Areas {
    pub top: Rect,
    pub bottom: Rect,
    pub state: Rect,
    pub job: Rect,
    pub plan: Rect,
    pub results: Rect,
    pub source: Rect,
    pub wide: bool,
}

pub fn is_wide(area: Rect) -> bool {
    area.width >= WIDE_COLUMNS
}

/// DESIGN.md §3: sidebar 40/48 columns; state/job/plan 17/6/rest (22/8/rest from 50 rows);
/// results/source 17/rest (22/rest from 50 rows). Below the design sizes the sidebar and canvas
/// shrink their fixed panes so every pane keeps at least a few rows.
pub fn layout(area: Rect) -> Option<Areas> {
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        return None;
    }
    let wide = is_wide(area);
    let tall = area.height >= 50;
    let rows = Split::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .split(area);
    let body = rows[1];
    let sidebar_width = if wide { 48 } else { 40 };
    let columns =
        Split::horizontal([Constraint::Length(sidebar_width), Constraint::Min(0)]).split(body);
    let (side, canvas) = (columns[0], columns[1]);

    let mut state_h = if tall { 22 } else { 17 };
    let mut job_h = if tall { 8 } else { 6 };
    let plan_min = 5;
    if state_h + job_h + plan_min > side.height {
        job_h = job_h.min(5);
        state_h = side.height.saturating_sub(job_h + plan_min).max(7);
    }
    let sidebar = Split::vertical([
        Constraint::Length(state_h),
        Constraint::Length(job_h),
        Constraint::Min(0),
    ])
    .split(side);

    let mut results_h = if tall { 22 } else { 17 };
    if results_h + 6 > canvas.height {
        results_h = canvas.height.saturating_sub(6).max(6);
    }
    let right = Split::vertical([Constraint::Length(results_h), Constraint::Min(0)]).split(canvas);

    Some(Areas {
        top: rows[0],
        bottom: rows[2],
        state: sidebar[0],
        job: sidebar[1],
        plan: sidebar[2],
        results: right[0],
        source: right[1],
        wide,
    })
}

/// Overlay rectangle centred horizontally and placed inside the results rows so no pane title row is hidden;
/// width follows DESIGN.md §3 (76 / 110 columns).
pub fn overlay(area: Rect, height: u16) -> Rect {
    let width = if is_wide(area) { 110 } else { 76 }.min(area.width.saturating_sub(4));
    let height = height.min(area.height.saturating_sub(2));
    let band = if area.height >= 50 { 22 } else { 17 };
    let y = (area.y + 1 + band_pad(band, height)).min(area.y + area.height - height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y,
        width,
        height,
    }
}

fn band_pad(band: u16, height: u16) -> u16 {
    band.saturating_sub(height) / 2
}

pub fn draw(f: &mut Frame, app: &App, theme: &Theme) {
    let area = f.area();
    let Some(areas) = layout(area) else {
        let message = Paragraph::new(Line::from(Span::styled(
            format!("terminal too small · {MIN_WIDTH}×{MIN_HEIGHT} minimum"),
            Style::default().fg(theme.orange),
        )))
        .alignment(Alignment::Center);
        let middle = Rect {
            y: area.y + area.height / 2,
            height: 1.min(area.height),
            ..area
        };
        f.render_widget(message, middle);
        return;
    };
    if app.memory_active {
        super::memory::draw(f, areas, app, theme);
        return;
    }
    state::draw(f, areas.state, app, theme);
    jobs::draw(f, areas.job, app, theme);
    plan::draw(f, areas.plan, app, theme);
    results::draw(f, areas.results, app, theme);
    source::draw(f, areas.source, app, theme);
    shell::draw_top(f, areas.top, app, theme);
    shell::draw_bottom(f, areas.bottom, app, theme);
    match &app.mode {
        Mode::Help => {
            let rect = overlay(area, 10);
            f.render_widget(Clear, rect);
            help::draw(f, rect, app, theme);
        }
        Mode::Confirm(_) => {
            let rect = overlay(area, 8);
            f.render_widget(Clear, rect);
            confirm::draw(f, rect, app, theme);
        }
        _ => {}
    }
}

/// One frame with the bottom bar replaced by `⠋ <label>`, drawn before a blocking call.
pub fn draw_busy(f: &mut Frame, app: &App, theme: &Theme, label: &str) {
    draw(f, app, theme);
    let area = f.area();
    if layout(area).is_none() {
        return;
    }
    let bar = Rect {
        y: area.y + area.height - 1,
        height: 1,
        ..area
    };
    f.render_widget(Clear, bar);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                format!(" {} ", app.spinner()),
                Style::default().fg(theme.orange),
            ),
            Span::styled(label.to_string(), widgets::text(theme)),
        ]))
        .style(Style::default().bg(theme.bar_bg)),
        bar,
    );
}

#[cfg(test)]
mod tests {
    use super::super::app::App;
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    fn rect(w: u16, h: u16) -> Rect {
        Rect::new(0, 0, w, h)
    }

    #[test]
    fn geometry_matches_the_design_table() {
        let a = layout(rect(120, 40)).unwrap();
        assert_eq!(
            (a.state.width, a.state.height, a.job.height, a.plan.height),
            (40, 17, 6, 15)
        );
        assert_eq!(
            (a.results.height, a.source.height, a.results.width),
            (17, 21, 80)
        );
        assert!(!a.wide);
        let b = layout(rect(220, 55)).unwrap();
        assert_eq!(
            (b.state.width, b.state.height, b.job.height, b.plan.height),
            (48, 22, 8, 23)
        );
        assert_eq!((b.results.height, b.source.height), (22, 31));
        assert!(b.wide);
        assert_eq!((a.top.height, a.bottom.height), (1, 1));
    }

    #[test]
    fn minimum_size_keeps_every_pane_and_smaller_is_refused() {
        let a = layout(rect(80, 24)).unwrap();
        for r in [a.state, a.job, a.plan, a.results, a.source] {
            assert!(r.width >= 8 && r.height >= 5, "{r:?}");
        }
        assert!(layout(rect(79, 24)).is_none() && layout(rect(80, 23)).is_none());
    }

    #[test]
    fn overlays_are_centred_and_sized_per_breakpoint() {
        let o = overlay(rect(120, 40), 10);
        assert_eq!((o.width, o.height, o.x, o.y), (76, 10, 22, 4));
        assert_eq!(overlay(rect(220, 55), 8).width, 110);
    }

    #[test]
    fn too_small_screen_names_the_minimum_and_draws_no_panes() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal
            .draw(|f| draw(f, &app, &super::super::theme::fallback()))
            .unwrap();
        let shown = terminal.backend().to_string();
        assert!(
            shown.contains("terminal too small · 80×24 minimum"),
            "{shown}"
        );
        assert!(!shown.contains("state"));
    }

    #[test]
    fn full_frame_has_five_tabs_one_badge_and_the_bottom_bar() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        for (w, h) in [(120, 40), (220, 55)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| draw(f, &app, &super::super::theme::fallback()))
                .unwrap();
            let shown = terminal.backend().to_string();
            for tab in [
                "¹state",
                "²job",
                "³plan",
                "⁴results",
                "⁵source",
                "[ NORMAL ]",
                "LORENGINE",
            ] {
                assert!(shown.contains(tab), "{w}x{h} missing {tab}");
            }
            assert!(shown.contains("daemon absent"), "{w}x{h}");
        }
    }
    #[test]
    fn l04_capture_index_reference() {
        let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        app.root = std::path::PathBuf::from("/example/project");
        for (w, h) in [(160, 48), (100, 30)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| draw(f, &app, &super::super::theme::fallback()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let rows: Vec<String> = (0..h)
                .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect())
                .collect();
            if w == 100 {
                assert!(rows
                    .last()
                    .unwrap()
                    .contains("opened · daemon absent · nothing started"));
            }
            std::fs::write(
                std::path::Path::new(&out).join(format!("index-reference-{w}x{h}.txt")),
                rows.join("\n") + "\n",
            )
            .unwrap();
        }
    }

    #[test]
    fn l04_memory_toggle_preserves_index_state() {
        use super::super::{
            app::{Command, Mode},
            keymap,
        };
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        app.memory.session = Some(super::super::memory::session::Session::fixture(
            dir.path().join("stores"),
            lorengine::query_stores::SpokenSide {
                identity: lorengine::query_stores::CallerIdentity::Worker,
                allowed: false,
                reason: "planted worker".into(),
            },
        ));
        app.query.text = "retained question".into();
        app.source_scroll = 9;
        let key = KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE);
        let command = keymap::resolve(&Mode::Normal, key);
        assert_eq!(command, Command::ToggleMemory);
        app.dispatch(command);
        assert!(app.memory_active);
        for command in [
            Command::Start,
            Command::Stop,
            Command::LockOff,
            Command::Unlock,
            Command::Apply,
            Command::Preview,
            Command::Health,
        ] {
            app.dispatch(command);
            assert_eq!(app.mode, Mode::Normal);
        }
        app.dispatch(Command::ToggleMemory);
        assert!(!app.memory_active);
        assert_eq!(app.query.text, "retained question");
        assert_eq!(app.source_scroll, 9);
        assert!(!std::fs::exists(dir.path().join(".lorengine/stores")).unwrap());
    }
}
