//! Read-only census, policy, plan and decision pages in the accepted terminal frame.
use super::super::adapter::fronts;
use super::{app::App, theme, ui};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use lorengine::{config::Config, Error, Result};
use ratatui::{
    backend::TestBackend,
    layout::Rect,
    style::Style,
    widgets::{Block, BorderType, Clear, Paragraph},
    Frame, Terminal,
};
use serde_json::Value;
use std::path::Path;

fn value(root: &Path, config: &Config, name: &str) -> Result<Value> {
    match name {
        "open" => Ok(Value::Null),
        "census" => Ok(serde_json::to_value(fronts::census(root, config)?)?),
        "policy" => fronts::policy(root, config, None),
        "plan" => Ok(serde_json::to_value(
            lorengine::engine::Engine::open(root, config.clone())?.plan_sync()?,
        )?),
        "decide" => Ok(fronts::status()),
        _ => Err(Error::InvalidInput("unknown terminal page".into())),
    }
}
fn draw(
    frame: &mut Frame,
    app: &App,
    theme: &theme::Theme,
    name: &str,
    value: &Value,
    row: usize,
    column: usize,
) {
    ui::draw(frame, app, theme);
    if name == "open" {
        return;
    }
    let Some(areas) = ui::layout(frame.area()) else {
        return;
    };
    let area = Rect {
        height: areas.results.height + areas.source.height,
        ..areas.results
    };
    frame.render_widget(Clear, area);
    let lines: Vec<_> = fronts::lines(value)
        .into_iter()
        .skip(row)
        .map(|s| s.chars().skip(column).collect::<String>())
        .collect();
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.accent))
        .title(format!("─┐▸{name} ┌"))
        .title_bottom(" arrows j/k PgUp/PgDn Home/End · ←/→ · q/esc return ");
    frame.render_widget(
        Paragraph::new(lines.join("\n"))
            .style(Style::default().fg(theme.fg_bright))
            .block(block),
        area,
    );
}
pub fn capture(root: &Path, config: &Config, source: Option<&Path>, name: &str) -> Result<()> {
    let value = value(root, config, name)?;
    let app = App::open(root, config, source);
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap_or_else(|e| match e {});
    terminal
        .draw(|f| draw(f, &app, &theme::fallback(), name, &value, 0, 0))
        .unwrap_or_else(|e| match e {});
    let buffer = terminal.backend().buffer();
    let screen: Vec<String> = (0..40)
        .map(|y| {
            (0..120)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    println!(
        "{}",
        serde_json::json!({"view":name,"value":value,"screen":screen,"width":120,"height":40})
    );
    Ok(())
}
pub fn run(
    terminal: &mut ratatui::DefaultTerminal,
    app: &App,
    theme: &theme::Theme,
    name: &str,
) -> Result<()> {
    let value = value(&app.root, &app.config, name)?;
    let mut row = 0usize;
    let mut column = 0usize;
    let last = fronts::lines(&value).len().saturating_sub(1);
    loop {
        terminal
            .draw(|f| draw(f, app, theme, name, &value, row, column))
            .map_err(super::io_error)?;
        if let Event::Key(key) = event::read().map_err(super::io_error)? {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
                KeyCode::Down | KeyCode::Char('j') => row = (row + 1).min(last),
                KeyCode::Up | KeyCode::Char('k') => row = row.saturating_sub(1),
                KeyCode::PageDown => row = (row + 20).min(last),
                KeyCode::PageUp => row = row.saturating_sub(20),
                KeyCode::Home => {
                    row = 0;
                    column = 0;
                }
                KeyCode::End => row = last,
                KeyCode::Right => column = column.saturating_add(20),
                KeyCode::Left => column = column.saturating_sub(20),
                _ => {}
            }
        }
    }
}
