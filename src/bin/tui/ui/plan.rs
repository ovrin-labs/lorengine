//! The ³plan pane: the admission preview as proposed, never as done.
use super::super::app::{App, Pane};
use super::super::format;
use super::super::theme::Theme;
use super::widgets;
use lorengine::types::WorkPlan;
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

const LABEL_WIDTH: usize = 11;

/// Greedy wrap of `text` into lines of at most `width` characters; over-long words are cut.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in format::safe(text).split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        while word.len() > width {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            lines.push(word.drain(..width).collect());
        }
        let word: String = word.into_iter().collect();
        let needed = if current.is_empty() {
            word.chars().count()
        } else {
            current.chars().count() + 1 + word.chars().count()
        };
        if needed > width {
            lines.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(&word);
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

fn rows<'a>(app: &App, plan: &WorkPlan, theme: &Theme, width: usize) -> Vec<Line<'a>> {
    let value_width = width.saturating_sub(LABEL_WIDTH).max(1);
    let text = || widgets::text(theme);
    let mut lines = vec![
        widgets::kv(
            theme,
            "scope",
            vec![Span::styled(
                format::truncate_middle(&format::rel_path(&plan.scope, &app.root), value_width),
                text(),
            )],
        ),
        widgets::kv(
            theme,
            "files",
            vec![Span::styled(
                format!(
                    "{} of {} · {} skipped",
                    format::count(plan.files_indexable),
                    format::count(plan.files_considered),
                    format::count(plan.files_skipped)
                ),
                text(),
            )],
        ),
        widgets::kv(
            theme,
            "bytes",
            vec![Span::styled(format::bytes(plan.bytes_indexable), text())],
        ),
        widgets::kv(
            theme,
            "chunks",
            vec![Span::styled(plan.embed_chunks.to_string(), text())],
        ),
        widgets::kv(
            theme,
            "rate",
            vec![Span::styled(
                format!("{} chunks/s", plan.sample_chunks_per_second),
                text(),
            )],
        ),
        widgets::kv(
            theme,
            "estimate",
            vec![Span::styled(
                format!(
                    "{} ms / {} threads",
                    plan.estimated_milliseconds, plan.estimate_threads
                ),
                text(),
            )],
        ),
        widgets::kv(
            theme,
            "existing",
            vec![Span::styled(
                plan.existing_generation
                    .as_deref()
                    .map_or("none".into(), format::short_id),
                text(),
            )],
        ),
        widgets::kv(
            theme,
            "write",
            vec![Span::styled(
                if plan.will_write {
                    "proposed"
                } else {
                    "none proposed"
                },
                text(),
            )],
        ),
    ];
    lines.push(if plan.blocked {
        widgets::kv(
            theme,
            "blocked",
            vec![Span::styled(
                "blocked",
                Style::default().fg(theme.red).add_modifier(Modifier::BOLD),
            )],
        )
    } else {
        widgets::kv(
            theme,
            "blocked",
            vec![Span::styled("no", widgets::muted(theme))],
        )
    });
    if plan.reasons.is_empty() {
        lines.push(widgets::kv(
            theme,
            "reasons",
            vec![Span::styled("—", widgets::muted(theme))],
        ));
    } else {
        let reason_style = if plan.blocked {
            Style::default().fg(theme.red)
        } else {
            text()
        };
        for (i, reason) in plan.reasons.iter().enumerate() {
            let number = format!("{} ", i + 1);
            let wrapped = wrap(reason, value_width.saturating_sub(number.chars().count()));
            for (j, part) in wrapped.into_iter().enumerate() {
                let label = if i == 0 && j == 0 { "reasons" } else { "" };
                let lead = if j == 0 {
                    number.clone()
                } else {
                    " ".repeat(number.chars().count())
                };
                lines.push(widgets::kv(
                    theme,
                    label,
                    vec![Span::styled(format!("{lead}{part}"), reason_style)],
                ));
            }
        }
    }
    lines
}

pub fn draw(f: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let block = widgets::pane_block(theme, Pane::Plan, app.focus == Pane::Plan, vec![], None);
    let inner = block.inner(area);
    let lines = match &app.preview {
        None => vec![Line::styled("no preview", widgets::muted(theme))],
        Some(plan) => {
            let all = rows(app, plan, theme, inner.width as usize);
            let top = app
                .plan_scroll
                .min(all.len().saturating_sub(inner.height as usize));
            all.into_iter().skip(top).collect()
        }
    };
    f.render_widget(Paragraph::new(lines).block(block), area);
}

#[cfg(test)]
mod tests {
    use super::super::super::app::App;
    use super::super::super::theme::fallback;
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};
    use std::path::PathBuf;

    fn app() -> (tempfile::TempDir, App) {
        let dir = tempfile::tempdir().unwrap();
        let app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        (dir, app)
    }

    fn plan(blocked: bool, reasons: &[&str]) -> WorkPlan {
        WorkPlan {
            operation: "index".into(),
            scope: PathBuf::from("/nowhere/docs/operator"),
            files_considered: 9,
            files_indexable: 7,
            files_skipped: 2,
            bytes_indexable: 42_189,
            embed_chunks: 0,
            sample_chunks: 0,
            sample_chunks_per_second: 0,
            estimate_threads: 2,
            estimated_milliseconds: 0,
            existing_generation: Some("9f3c21ab7e0d4c5a".into()),
            will_write: true,
            blocked,
            reasons: reasons.iter().map(|r| r.to_string()).collect(),
        }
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

    #[test]
    fn plan_snapshot_no_preview_120x40_and_220x55() {
        let (_dir, app) = app();
        for (w, h) in [(120, 40), (220, 55)] {
            let shown = render(&app, w, h);
            assert!(
                shown.contains("no preview")
                    && shown.contains("a preview")
                    && shown.contains("y apply"),
                "{shown}"
            );
            assert!(!shown.contains("proposed"));
            clean(&shown);
        }
    }

    #[test]
    fn plan_snapshot_two_reasons_and_blocked_120x40_and_220x55() {
        let (_dir, mut app) = app();
        app.preview = Some(plan(
            true,
            &[
                "scope contains a path the policy excludes from admission",
                "daemon is locked off",
            ],
        ));
        for (w, h) in [(120, 40), (220, 55)] {
            let shown = render(&app, w, h);
            for needle in [
                "7 of 9 · 2 skipped",
                "41.2 KiB",
                "9f3c21ab",
                "proposed",
                "blocked",
                "1 scope contains",
                "2 daemon is locked off",
            ] {
                assert!(shown.contains(needle), "{w}x{h} missing {needle}\n{shown}");
            }
            assert!(!shown.contains("will write"));
            assert!(!shown.contains("blocked    no"));
            clean(&shown);
        }
    }

    #[test]
    fn plan_snapshot_clean_preview_says_blocked_no_and_dash() {
        let (_dir, mut app) = app();
        app.preview = Some(plan(false, &[]));
        let shown = render(&app, 120, 40);
        assert!(
            shown.contains("blocked    no") && shown.contains("reasons    —"),
            "{shown}"
        );
    }

    #[test]
    fn plan_scroll_moves_the_rows() {
        let (_dir, mut app) = app();
        let reasons: Vec<String> = (0..20).map(|i| format!("reason number {i}")).collect();
        let refs: Vec<&str> = reasons.iter().map(String::as_str).collect();
        app.preview = Some(plan(true, &refs));
        assert!(render(&app, 120, 40).contains("scope"));
        app.plan_scroll = 100;
        let shown = render(&app, 120, 40);
        assert!(!shown.contains("│scope"), "{shown}");
        assert!(shown.contains("reason number 19"), "{shown}");
    }
}
