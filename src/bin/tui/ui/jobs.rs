//! The ²job pane: the observed job, the admission request in flight and a cancel standing.
use super::super::app::{App, Chip, Pane};
use super::super::format;
use super::super::theme::Theme;
use super::widgets;
use lorengine::types::JobState;
use ratatui::{
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

const LABEL_WIDTH: usize = 11;

fn state_chip(theme: &Theme, state: JobState) -> (char, &'static str, Color) {
    match state {
        JobState::Running => ('●', "RUNNING", theme.green),
        JobState::Completed => ('●', "COMPLETED", theme.green),
        JobState::Cancelled => ('✕', "CANCELLED", theme.red),
        JobState::Interrupted => ('✕', "INTERRUPTED", theme.red),
        JobState::Queued => ('◐', "QUEUED", theme.orange),
        JobState::Unknown => ('◐', "UNKNOWN", theme.orange),
    }
}

/// The cancel row is derived from the last message, which is the only record of a cancel attempt.
fn cancel_row<'a>(app: &App, theme: &Theme, value_width: usize) -> Option<Line<'a>> {
    let text = app.message.text.as_str();
    let (chip, phrase, color) = if text.starts_with("cancel requested") {
        let full = "requested · pending, not terminal";
        (
            '◐',
            if full.chars().count() + 2 <= value_width {
                full
            } else {
                "pending · not terminal"
            }
            .to_string(),
            theme.orange,
        )
    } else if text.starts_with("job is terminal") {
        let full = "not sent · job is terminal";
        (
            '✕',
            if full.chars().count() + 2 <= value_width {
                full
            } else {
                "not sent · terminal"
            }
            .to_string(),
            theme.red,
        )
    } else if text.starts_with("no observed job") {
        (
            '✕',
            if "not sent · no observed job".chars().count() + 2 <= value_width {
                "not sent · no observed job"
            } else {
                "not sent · no job"
            }
            .to_string(),
            theme.red,
        )
    } else {
        return None;
    };
    Some(widgets::kv(
        theme,
        "cancel",
        vec![
            Span::styled(format!("{chip} "), Style::default().fg(color)),
            Span::styled(phrase, Style::default().fg(color)),
        ],
    ))
}

/// The job row, plus an `operation` row when the operation does not fit beside the state.
fn job_rows<'a>(app: &App, theme: &Theme, value_width: usize) -> Vec<Line<'a>> {
    let Some(job) = &app.job else {
        return vec![widgets::kv(
            theme,
            "job",
            vec![Span::styled("not observed", widgets::muted(theme))],
        )];
    };
    let (glyph, word, color) = state_chip(theme, job.state);
    let id = format::short_id(&job.job_id);
    let operation = format::safe(&job.operation);
    // The state is what the operator must read, so the operation gives way when the row is tight.
    let fixed = id.chars().count() + 3 + 3 + 2 + word.len();
    let room = value_width.saturating_sub(fixed);
    let state = Span::styled(format!("{glyph} {word}"), Style::default().fg(color));
    if operation.chars().count() <= room {
        return vec![widgets::kv(
            theme,
            "job",
            vec![
                Span::styled(format!("{id} · {operation} · "), widgets::text(theme)),
                state,
            ],
        )];
    }
    vec![
        widgets::kv(
            theme,
            "job",
            vec![
                Span::styled(format!("{id} · "), widgets::text(theme)),
                state,
            ],
        ),
        widgets::kv(
            theme,
            "operation",
            vec![Span::styled(
                format::truncate_end(&operation, value_width),
                widgets::text(theme),
            )],
        ),
    ]
}

fn admission_row<'a>(app: &App, theme: &Theme, value_width: usize) -> Line<'a> {
    let spans = if let Some(admission) = &app.admission {
        let head = format!(
            "{} pending · {} · ",
            app.spinner(),
            format::minutes(admission.started.elapsed().as_secs())
        );
        let scope = format::truncate_middle(
            &format::rel_path(&admission.scope, &app.root),
            value_width.saturating_sub(head.chars().count()).max(4),
        );
        vec![
            Span::styled(head, Style::default().fg(theme.orange)),
            Span::styled(scope, widgets::text(theme)),
        ]
    } else if let Some(result) = &app.admission_result {
        let color = widgets::chip_color(theme, result.chip);
        let phrase = format::truncate_end(&result.text, value_width.saturating_sub(2));
        let glyph = if result.chip == Chip::Ok {
            '●'
        } else {
            result.chip.glyph()
        };
        vec![Span::styled(
            format!("{glyph} {phrase}"),
            Style::default().fg(color),
        )]
    } else {
        vec![Span::styled("none", widgets::muted(theme))]
    };
    widgets::kv(theme, "admission", spans)
}

pub fn draw(f: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let block = widgets::pane_block(theme, Pane::Job, app.focus == Pane::Job, vec![], None);
    let inner = block.inner(area);
    let value_width = (inner.width as usize).saturating_sub(LABEL_WIDTH).max(1);

    let generation = app
        .job
        .as_ref()
        .and_then(|j| j.generation_id.as_deref())
        .map(|g| {
            widgets::kv(
                theme,
                "generation",
                vec![Span::styled(format::short_id(g), widgets::text(theme))],
            )
        });
    let reasons = app
        .job
        .as_ref()
        .map(|j| j.reasons.join("; "))
        .filter(|r| !r.is_empty());
    let reasons_row = widgets::kv(
        theme,
        "reasons",
        vec![match &reasons {
            Some(text) => Span::styled(
                format::truncate_end(&format::safe(text), value_width),
                Style::default().fg(theme.red),
            ),
            None => Span::styled("—", widgets::muted(theme)),
        }],
    );

    let mut lines = job_rows(app, theme, value_width);
    lines.extend(generation);
    let reasons_at = lines.len();
    lines.push(reasons_row);
    lines.push(admission_row(app, theme, value_width));
    lines.extend(cancel_row(app, theme, value_width));
    // A tight pane drops the empty reasons row before it drops anything that carries information.
    if lines.len() > inner.height as usize && reasons.is_none() {
        lines.remove(reasons_at);
    }
    f.render_widget(Paragraph::new(lines).block(block), area);
}

#[cfg(test)]
mod tests {
    use super::super::super::app::{Admission, App, Message};
    use super::super::super::theme::fallback;
    use super::*;
    use lorengine::types::JobReceipt;
    use ratatui::{backend::TestBackend, Terminal};
    use std::{sync::mpsc, time::Instant};

    fn app() -> (tempfile::TempDir, App) {
        let dir = tempfile::tempdir().unwrap();
        let app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        (dir, app)
    }

    fn receipt(state: JobState, generation: Option<&str>) -> JobReceipt {
        JobReceipt {
            omissions: vec![],
            embedded: 0,
            reused: 0,
            schema_version: 1,
            job_id: "7c1d9e02-aaaa-bbbb-cccc-000000000000".into(),
            operation: "index_delta".into(),
            state,
            generation_id: generation.map(String::from),
            reasons: vec![],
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
    fn job_snapshot_not_observed_shows_none_and_hints() {
        let (_dir, app) = app();
        for (w, h) in [(120, 40), (220, 55)] {
            let shown = render(&app, w, h);
            for needle in [
                "job        not observed",
                "admission  none",
                "o observe",
                "v status",
                "n cancel",
            ] {
                assert!(shown.contains(needle), "{w}x{h} missing {needle}\n{shown}");
            }
            clean(&shown);
        }
    }

    #[test]
    fn job_snapshot_running_with_admission_pending_and_cancel_requested() {
        let (_dir, mut app) = app();
        app.job = Some(receipt(JobState::Running, None));
        let (_tx, receiver) = mpsc::channel();
        app.admission = Some(Admission {
            receiver,
            worker: None,
            started: Instant::now(),
            scope: app.root.join("docs/operator"),
        });
        app.tick = 3;
        app.message = Message::new(Chip::Pending, "cancel requested · pending, not terminal");
        for (w, h) in [(120, 40), (220, 55)] {
            let shown = render(&app, w, h);
            for needle in [
                "7c1d9e02",
                "● RUNNING",
                "index_delta",
                "⠸ pending · 0:00 · ",
                "◐ ",
            ] {
                assert!(shown.contains(needle), "{w}x{h} missing {needle}\n{shown}");
            }
            assert!(shown.contains("not terminal"), "{w}x{h}\n{shown}");
            assert_eq!(
                shown.contains("◐ requested · pending, not terminal"),
                w >= 160,
                "{w}x{h}\n{shown}"
            );
            assert!(!shown.contains("COMPLETED"));
            clean(&shown);
        }
    }

    #[test]
    fn job_snapshot_completed_with_generation_and_last_admission_result() {
        let (_dir, mut app) = app();
        app.job = Some(receipt(JobState::Completed, Some("9f3c21ab7e0d4c5a")));
        app.admission_result = Some(Message::new(Chip::Ok, "completed · gen 9f3c21ab"));
        for (w, h) in [(120, 40), (220, 55)] {
            let shown = render(&app, w, h);
            for needle in [
                "● COMPLETED",
                "generation 9f3c21ab",
                "● completed · gen 9f3c21ab",
            ] {
                assert!(shown.contains(needle), "{w}x{h} missing {needle}\n{shown}");
            }
            assert!(!shown.contains("pending ·"));
            clean(&shown);
        }
    }

    #[test]
    fn job_snapshot_refused_cancel_and_terminal_states_use_their_words() {
        let (_dir, mut app) = app();
        app.job = Some(receipt(JobState::Cancelled, None));
        app.message = Message::new(Chip::Err, "job is terminal · nothing sent");
        let shown = render(&app, 120, 40);
        assert!(
            shown.contains("✕ CANCELLED") && shown.contains("✕ not sent · terminal"),
            "{shown}"
        );
        app.job = Some(receipt(JobState::Interrupted, None));
        app.message = Message::new(Chip::Info, "other");
        let shown = render(&app, 120, 40);
        assert!(
            shown.contains("✕ INTERRUPTED") && !shown.contains("cancel     "),
            "{shown}"
        );
    }
}
