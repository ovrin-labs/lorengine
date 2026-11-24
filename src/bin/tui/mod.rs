//! Native terminal UI: event loop, terminal guard and entry point. The previous UI stays in
//! `terminal/` and is reachable with `--legacy`.
#![allow(dead_code)]

pub mod app;
pub mod format;
pub mod fronts;
pub mod ipc;
pub mod keymap;
pub mod memory;
pub mod theme;
pub mod ui;

use crossterm::event::{self, Event, KeyEventKind};
use lorengine::{config::Config, Error, Result};
use ratatui::DefaultTerminal;
use std::io::{self, IsTerminal};
use std::path::Path;
use std::time::Duration;

/// Entry options from the command line.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// `ansi`, a theme file path, or `None` for `$LORENGINE_THEME` / the Omarchy theme.
    pub theme: Option<String>,
}

fn io_error(error: io::Error) -> Error {
    Error::Protocol(error.to_string())
}

pub fn run(
    root: &Path,
    config: &Config,
    config_source: Option<&Path>,
    opts: Options,
) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(Error::InvalidInput(
            "TUI requires a native terminal (PTY)".into(),
        ));
    }
    let theme = theme::load(opts.theme.as_deref());
    let mut app = app::App::open(root, config, config_source);
    // Raw mode, alternate screen and a panic hook that restores both: the release profile aborts
    // on panic, so Drop would never run.
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app, &theme);
    if app.admission.is_some() {
        let _ = terminal.draw(|f| ui::draw_busy(f, &app, &theme, "Finishing current request…"));
    }
    app.drain_requests();
    ratatui::restore();
    result
}

fn event_loop(
    terminal: &mut DefaultTerminal,
    app: &mut app::App,
    theme: &theme::Theme,
) -> Result<()> {
    loop {
        if app.memory.poll() {
            app.dirty = true;
        }
        if app.dirty || app.admission.is_some() {
            terminal
                .draw(|f| ui::draw(f, app, theme))
                .map_err(io_error)?;
            app.dirty = false;
        }
        if event::poll(Duration::from_millis(250)).map_err(io_error)? {
            match event::read().map_err(io_error)? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if app.memory_active {
                        use crossterm::event::{KeyCode, KeyModifiers};
                        if (!app.memory.editing_text()
                            && key.code == KeyCode::Char('c')
                            && key.modifiers.contains(KeyModifiers::CONTROL))
                            || (!app.memory.has_modal()
                                && matches!(key.code, KeyCode::Char('m') | KeyCode::Char('q')))
                        {
                            app.dispatch(keymap::resolve(&app::Mode::Normal, key));
                        } else {
                            app.memory.dispatch(key);
                        }
                        app.dirty = true;
                        if app.should_quit {
                            return Ok(());
                        }
                        continue;
                    }
                    if !app.memory_active && app.mode == app::Mode::Normal {
                        let page = match key.code {
                            crossterm::event::KeyCode::Char('C') => Some("census"),
                            crossterm::event::KeyCode::Char('P') => Some("policy"),
                            crossterm::event::KeyCode::Char('E') => Some("plan"),
                            crossterm::event::KeyCode::Char('D') => Some("decide"),
                            _ => None,
                        };
                        if let Some(page) = page {
                            if let Err(error) = fronts::run(terminal, app, theme, page) {
                                app.message = app::Message::new(app::Chip::Err, error.to_string());
                            }
                            terminal.clear().map_err(io_error)?;
                            app.dirty = true;
                            continue;
                        }
                    }
                    if !app.memory_active
                        && app.mode == app::Mode::Normal
                        && key.code == crossterm::event::KeyCode::Char('p')
                    {
                        let view = lorengine::light_store::GovernedView::read(
                            &lorengine::instant_hooks::HookSettings::from_environment(),
                            "",
                        );
                        governed_loop(terminal, &view)?;
                        terminal.clear().map_err(io_error)?;
                        app.dirty = true;
                        continue;
                    }
                    let command = keymap::resolve(&app.mode, key);
                    if let Some(label) = app.blocking_label(&command) {
                        terminal
                            .draw(|f| ui::draw_busy(f, app, theme, label))
                            .map_err(io_error)?;
                    }
                    app.dispatch(command);
                }
                Event::Resize(_, _) => app.dirty = true,
                _ => {}
            }
        } else {
            app.tick();
        }
        if app.needs_clear {
            // `ensure_up` prints into the alternate screen; diff rendering would keep those bytes.
            terminal.clear().map_err(io_error)?;
            app.needs_clear = false;
            app.dirty = true;
        }
        if app.should_quit {
            return Ok(());
        }
    }
}

/// Read-only terminal fact browser. Used by both native TUI navigation and finite captures.
#[derive(Default)]
struct GovernedScreen {
    row: usize,
    column: usize,
    quit: bool,
}
impl GovernedScreen {
    fn dispatch(&mut self, code: crossterm::event::KeyCode, length: usize) {
        use crossterm::event::KeyCode;
        match code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.row = (self.row + 1).min(length.saturating_sub(1))
            }
            KeyCode::Up | KeyCode::Char('k') => self.row = self.row.saturating_sub(1),
            KeyCode::PageDown => self.row = (self.row + 20).min(length.saturating_sub(1)),
            KeyCode::PageUp => self.row = self.row.saturating_sub(20),
            KeyCode::Right => self.column = self.column.saturating_add(40),
            KeyCode::Left => self.column = self.column.saturating_sub(40),
            KeyCode::Home => {
                self.row = 0;
                self.column = 0;
            }
            KeyCode::End => self.row = length.saturating_sub(1),
            KeyCode::Esc | KeyCode::Char('q') => self.quit = true,
            _ => {}
        }
    }
    fn draw(&self, frame: &mut ratatui::Frame, lines: &[String]) {
        use ratatui::{
            layout::{Constraint, Layout},
            widgets::Paragraph,
        };
        let areas =
            Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).split(frame.area());
        frame.render_widget(Paragraph::new("Governed index / policy / caller | p opens | arrows j/k PgUp/PgDn Home/End | q returns"), areas[0]);
        let visible: Vec<ratatui::text::Line> = lines
            .iter()
            .skip(self.row)
            .take(areas[1].height as usize)
            .map(|line| {
                ratatui::text::Line::raw(line.chars().skip(self.column).collect::<String>())
            })
            .collect();
        frame.render_widget(Paragraph::new(visible), areas[1]);
    }
}
fn governed_loop(
    terminal: &mut DefaultTerminal,
    view: &lorengine::light_store::GovernedView,
) -> Result<()> {
    let lines = view.lines();
    let mut screen = GovernedScreen::default();
    loop {
        terminal
            .draw(|frame| screen.draw(frame, &lines))
            .map_err(io_error)?;
        if let Event::Key(key) = event::read().map_err(io_error)? {
            if key.kind == KeyEventKind::Press {
                screen.dispatch(key.code, lines.len());
            }
        }
        if screen.quit {
            return Ok(());
        }
    }
}
pub fn governed(view: &lorengine::light_store::GovernedView, capture: bool) -> Result<()> {
    if capture {
        // Every row is reached by the same Down dispatch and drawn by the production screen.
        let lines = view.lines();
        let width = lines
            .iter()
            .map(|s| s.chars().count())
            .max()
            .unwrap_or(1)
            .max(100);
        if width > 4096 {
            return Err(Error::InvalidInput(
                "fact exceeds finite capture width; use native horizontal navigation".into(),
            ));
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width as u16, 4))
                .unwrap_or_else(|error| match error {});
        let mut screen = GovernedScreen::default();
        let mut frames = Vec::new();
        for _ in &lines {
            terminal
                .draw(|frame| screen.draw(frame, &lines))
                .unwrap_or_else(|error| match error {});
            let buffer = terminal.backend().buffer();
            let rows: Vec<String> = (0..4)
                .map(|y| {
                    (0..width as u16)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                        .trim_end()
                        .to_owned()
                })
                .collect();
            frames.push(serde_json::json!({"row":screen.row,"navigation":"Down","screen":rows}));
            screen.dispatch(crossterm::event::KeyCode::Down, lines.len());
        }
        println!(
            "{}",
            serde_json::json!({"backend":"Ratatui TestBackend; production GovernedScreen draw/dispatch", "frames":frames})
        );
        return Ok(());
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(Error::InvalidInput(
            "TUI requires a native terminal (PTY)".into(),
        ));
    }
    let mut terminal = ratatui::init();
    let result = governed_loop(&mut terminal, view);
    ratatui::restore();
    result
}

#[cfg(test)]
mod t120_tests {
    use super::*;
    use crossterm::event::KeyCode;
    #[test]
    fn t120_navigation_reaches_ends_and_returns_without_confirmation() {
        let mut screen = GovernedScreen::default();
        screen.dispatch(KeyCode::End, 100);
        assert_eq!(screen.row, 99);
        screen.dispatch(KeyCode::Down, 100);
        assert_eq!(screen.row, 99);
        screen.dispatch(KeyCode::PageUp, 100);
        assert_eq!(screen.row, 79);
        screen.dispatch(KeyCode::Right, 100);
        assert_eq!(screen.column, 40);
        screen.dispatch(KeyCode::Home, 100);
        assert_eq!((screen.row, screen.column), (0, 0));
        screen.dispatch(KeyCode::Esc, 100);
        assert!(screen.quit);
    }
}
