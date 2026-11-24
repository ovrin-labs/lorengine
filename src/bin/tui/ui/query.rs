//! Refinement chips, the quoted query and the degraded-badge decision for the ⁴results pane,
//! plus the search/path input line helper.
use super::super::app::{Input, Mode, QueryState};
use super::super::format;
use super::super::theme::Theme;
use super::widgets;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

/// Chip labels and values: `scope all · limit 5 · boost 1 · excluded chunks 0 · paths 1`.
/// `compact` is the wide title-row form: `all · limit 5 · boost 1 · excl 0/1`.
pub fn chip_parts(query: &QueryState, compact: bool) -> Vec<(&'static str, String)> {
    let o = &query.options;
    let scope = query.scope.label().to_string();
    if compact {
        vec![
            ("", scope),
            ("limit", o.limit.to_string()),
            ("boost", o.boost_paths.len().to_string()),
            (
                "excl",
                format!("{}/{}", o.exclude_chunk_ids.len(), o.exclude_paths.len()),
            ),
        ]
    } else {
        vec![
            ("scope", scope),
            ("limit", o.limit.to_string()),
            ("boost", o.boost_paths.len().to_string()),
            ("excluded chunks", o.exclude_chunk_ids.len().to_string()),
            ("paths", o.exclude_paths.len().to_string()),
        ]
    }
}

/// Plain text of the chips, joined with ` · `.
pub fn chips_text(query: &QueryState, compact: bool) -> String {
    chip_parts(query, compact)
        .into_iter()
        .map(|(label, value)| {
            if label.is_empty() {
                value
            } else {
                format!("{label} {value}")
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Styled chips: labels dim, values bright, a value that differs from the default in accent.
pub fn chip_spans(theme: &Theme, query: &QueryState, compact: bool) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (i, (label, value)) in chip_parts(query, compact).into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" · ", widgets::muted(theme)));
        }
        if !label.is_empty() {
            spans.push(Span::styled(format!("{label} "), widgets::dim(theme)));
        }
        let touched = match label {
            "boost" | "excluded chunks" | "paths" => value != "0",
            "excl" => value != "0/0",
            _ => false,
        };
        let color = if touched {
            theme.accent
        } else {
            theme.fg_bright
        };
        spans.push(Span::styled(value, Style::default().fg(color)));
    }
    spans
}

/// The query as a quoted title string, middle-clipped to `width` cells including the quotes.
pub fn quoted(text: &str, width: usize) -> String {
    let clean = format::safe(text.trim());
    let room = width.saturating_sub(2).max(1);
    format!("\"{}\"", format::truncate_end(&clean, room))
}

/// The DEGRADED badge shows exactly when the engine's own semantic notice is set on the query.
pub fn is_degraded(query: &QueryState) -> bool {
    query.degraded.is_some()
}

/// `DEGRADED` in orange, or `None` for a healthy query.
pub fn degraded_badge(theme: &Theme, query: &QueryState) -> Option<Span<'static>> {
    is_degraded(query).then(|| {
        Span::styled(
            "DEGRADED",
            Style::default()
                .fg(theme.orange)
                .add_modifier(Modifier::BOLD),
        )
    })
}

/// Input line for SEARCH and PATH modes, with the cursor column; `None` in other modes.
pub fn prompt_line(theme: &Theme, mode: &Mode, width: u16) -> Option<(Line<'static>, u16)> {
    let (prompt, input): (&str, &Input) = match mode {
        Mode::Search(input) => (" / ", input),
        Mode::Path(input) => (" path ", input),
        _ => return None,
    };
    Some(widgets::input_line(theme, prompt, input, width))
}

#[cfg(test)]
mod tests {
    use super::super::super::theme::fallback;
    use super::*;

    #[test]
    fn chips_follow_the_options() {
        let mut q = QueryState::new();
        assert_eq!(
            chips_text(&q, false),
            "scope all · limit 5 · boost 0 · excluded chunks 0 · paths 0"
        );
        q.options.boost_paths.push("src/a.rs".into());
        q.options.exclude_paths.push("src/b.rs".into());
        assert_eq!(
            chips_text(&q, false),
            "scope all · limit 5 · boost 1 · excluded chunks 0 · paths 1"
        );
        assert_eq!(chips_text(&q, true), "all · limit 5 · boost 1 · excl 0/1");
    }

    #[test]
    fn degraded_badge_tracks_the_query_state() {
        let theme = fallback();
        let mut q = QueryState::new();
        assert!(degraded_badge(&theme, &q).is_none());
        q.degraded = Some("semantic: bootstrap".into());
        assert_eq!(degraded_badge(&theme, &q).unwrap().content, "DEGRADED");
    }

    #[test]
    fn quoted_text_is_clipped_inside_its_quotes() {
        assert_eq!(quoted("where is it", 40), "\"where is it\"");
        let clipped = quoted("a very long question about the daemon socket", 12);
        assert_eq!(clipped.chars().count(), 12);
        assert!(clipped.starts_with('"') && clipped.ends_with('"') && clipped.contains('…'));
    }

    #[test]
    fn prompt_line_exists_only_for_input_modes() {
        let theme = fallback();
        assert!(prompt_line(&theme, &Mode::Normal, 40).is_none());
        let mut input = Input::default();
        input.insert('x');
        let (line, column) = prompt_line(&theme, &Mode::Search(input), 40).unwrap();
        assert_eq!(line.spans[0].content, " / ");
        assert_eq!(column, 4);
    }
}
