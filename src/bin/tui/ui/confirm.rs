//! The confirm modal: one renderer for every `ConfirmAction`, typed-YES input.
use super::super::app::{App, Mode};
use super::super::format;
use super::super::theme::Theme;
use super::widgets;
use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Paragraph},
    Frame,
};

pub fn draw(f: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let Mode::Confirm(confirm) = &app.mode else {
        return;
    };
    let border = widgets::border_style(theme, true);
    let title = format::truncate_end(
        &format::safe(&confirm.title),
        (area.width as usize).saturating_sub(24).max(8),
    );
    let mut bottom = vec![Span::styled("─", border)];
    for (key, word) in [("↵", "confirm"), ("esc", "cancel")] {
        bottom.push(Span::styled("┘", border));
        bottom.push(Span::styled(key, Style::default().fg(theme.accent)));
        bottom.push(Span::styled(format!(" {word}"), widgets::dim(theme)));
        bottom.push(Span::styled("└", border));
    }
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title_top(Line::from(vec![
            Span::styled("─┐", border),
            Span::styled("▸confirm ", widgets::title_style(theme, true)),
            Span::styled("┌─┐ ", border),
            Span::styled(title, widgets::text(theme)),
            Span::styled(" ┌", border),
        ]))
        .title_bottom(Line::from(bottom));
    let inner = block.inner(area);
    let width = (inner.width as usize).saturating_sub(4);

    let mut lines = vec![Line::raw("")];
    for fact in confirm.facts.iter().take(2) {
        lines.push(Line::from(Span::styled(
            format!("  {}", format::truncate_end(&format::safe(fact), width)),
            widgets::text(theme),
        )));
    }
    while lines.len() < 3 {
        lines.push(Line::raw(""));
    }
    lines.push(Line::raw(""));
    let chars: Vec<char> = confirm.input.text.chars().collect();
    let cursor = confirm.input.cursor.min(chars.len());
    let before: String = chars[..cursor].iter().collect();
    let after: String = chars[cursor..].iter().collect();
    lines.push(Line::from(vec![
        Span::styled("  type YES  ", Style::default().fg(theme.accent)),
        Span::styled(before, widgets::text(theme)),
        Span::styled("▏", Style::default().fg(theme.accent)),
        Span::styled(after, widgets::text(theme)),
    ]));
    f.render_widget(Paragraph::new(lines).block(block), area);
}

#[cfg(test)]
mod tests {
    use super::super::super::app::{Command, ConfirmAction};
    use super::super::super::theme::fallback;
    use super::*;
    use lorengine::types::{JobReceipt, JobState, WorkPlan};
    use ratatui::{backend::TestBackend, Terminal};
    use std::path::PathBuf;

    fn app() -> (tempfile::TempDir, App) {
        let dir = tempfile::tempdir().unwrap();
        let app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        (dir, app)
    }

    fn render(app: &App, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| super::super::draw(f, app, &fallback()))
            .unwrap();
        terminal.backend().to_string()
    }

    fn clean(shown: &str) {
        assert!(!shown.contains("null") && !shown.contains("{\""), "{shown}");
    }

    fn plan(root: &std::path::Path) -> WorkPlan {
        WorkPlan {
            operation: "index".into(),
            scope: root.join("docs/operator"),
            files_considered: 7,
            files_indexable: 7,
            files_skipped: 0,
            bytes_indexable: 42_189,
            embed_chunks: 0,
            sample_chunks: 0,
            sample_chunks_per_second: 0,
            estimate_threads: 2,
            estimated_milliseconds: 0,
            existing_generation: Some("9f3c21ab7e0d4c5a".into()),
            will_write: true,
            blocked: false,
            reasons: vec![],
        }
    }

    #[test]
    fn confirm_snapshot_admit_modal_with_empty_input() {
        let (_dir, mut app) = app();
        app.preview = Some(plan(&app.root.clone()));
        app.dispatch(Command::Apply);
        assert!(
            matches!(&app.mode, Mode::Confirm(c) if matches!(c.action, ConfirmAction::Admit(_)))
        );
        for (w, h) in [(120, 40), (220, 55)] {
            let shown = render(&app, w, h);
            for needle in [
                "confirm ┌─┐ admit docs/operator",
                "7 files · 41.2 KiB",
                "type YES  ▏",
                "↵ confirm",
                "esc cancel",
                "[ CONFIRM ]",
            ] {
                assert!(shown.contains(needle), "{w}x{h} missing {needle}\n{shown}");
            }
            clean(&shown);
        }
    }

    #[test]
    fn confirm_snapshot_cancel_modal_with_partial_input_ye() {
        let (_dir, mut app) = app();
        app.job = Some(JobReceipt {
            omissions: vec![],
            embedded: 0,
            reused: 0,
            schema_version: 1,
            job_id: "7c1d9e02-aaaa".into(),
            operation: "index_delta".into(),
            state: JobState::Running,
            generation_id: None,
            reasons: vec![],
        });
        app.dispatch(Command::Cancel);
        for c in "YE".chars() {
            app.dispatch(Command::InputChar(c));
        }
        for (w, h) in [(120, 40), (220, 55)] {
            let shown = render(&app, w, h);
            for needle in [
                "confirm ┌─┐ cancel job 7c1d9e02",
                "7c1d9e02 · index_delta",
                "type YES  YE▏",
            ] {
                assert!(shown.contains(needle), "{w}x{h} missing {needle}\n{shown}");
            }
            clean(&shown);
        }
    }

    #[test]
    fn confirm_modal_is_sized_per_breakpoint() {
        let (_dir, mut app) = app();
        app.dispatch(Command::Start);
        let narrow = render(&app, 120, 40);
        let wide = render(&app, 220, 55);
        let width_of = |shown: &str| {
            shown
                .lines()
                .find(|l| l.contains("▸confirm"))
                .map(|l| l.chars().filter(|c| *c != ' ').count())
                .unwrap_or(0)
        };
        assert!(narrow.contains("start daemon") && wide.contains("start daemon"));
        assert!(width_of(&wide) > width_of(&narrow));
        let _ = PathBuf::new();
    }
}
