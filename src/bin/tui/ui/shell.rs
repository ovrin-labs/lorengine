//! Top bar (wordmark, version, project, mode badge) and bottom bar (event chip and phrase with the
//! global hints, or the SEARCH / PATH input line). Reads `&App` and `&Theme` only.
use super::super::app::{App, Input, Mode};
use super::super::format;
use super::super::keymap;
use super::super::theme::Theme;
use super::widgets;
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

/// Cursor glyph of the input line (DESIGN.md §4.5).
const CURSOR: &str = "▏";

fn width_of(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}

/// Keep `spans` within `width` cells; the first span that does not fit is cut with `…`.
pub fn fit_spans<'a>(spans: Vec<Span<'a>>, width: usize) -> Vec<Span<'a>> {
    let mut used = 0;
    let mut out = Vec::with_capacity(spans.len());
    for span in spans {
        let w = span.width();
        if used + w <= width {
            used += w;
            out.push(span);
            continue;
        }
        let room = width.saturating_sub(used);
        if room > 0 {
            out.push(Span::styled(
                format::truncate_end(&span.content, room),
                span.style,
            ));
        }
        break;
    }
    out
}

/// `key word` hint pairs joined by two spaces, ending with one space.
pub(crate) fn hint_spans<'a>(theme: &Theme, hints: &[(&'a str, &'a str)]) -> Vec<Span<'a>> {
    spaced_hint_spans(theme, hints, "  ")
}

fn spaced_hint_spans<'a>(
    theme: &Theme,
    hints: &[(&'a str, &'a str)],
    spacing: &str,
) -> Vec<Span<'a>> {
    let mut spans = Vec::with_capacity(hints.len() * 2);
    for (i, (key, word)) in hints.iter().enumerate() {
        let gap = if i + 1 == hints.len() { " " } else { spacing };
        spans.push(Span::styled(*key, Style::default().fg(theme.accent)));
        spans.push(Span::styled(format!(" {word}{gap}"), widgets::dim(theme)));
    }
    spans
}

fn render_right(f: &mut Frame, area: Rect, spans: Vec<Span<'_>>, background: Style) {
    let width = width_of(&spans) as u16;
    if width == 0 || width > area.width {
        return;
    }
    let at = Rect {
        x: area.x + area.width - width,
        width,
        ..area
    };
    f.render_widget(Paragraph::new(Line::from(spans)).style(background), at);
}

/// ` LORENGINE  v<version>   <project>` left, `[ MODE ] ` right, on `Theme.bar_bg`.
pub fn draw_top(f: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let background = Style::default().bg(theme.bar_bg);
    let badge = widgets::mode_badge(theme, &app.mode);
    let badge_width = badge.width() + 1;
    let wordmark = Span::styled(
        " LORENGINE",
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    );
    let version = Span::styled(format!("  v{}   ", app.version), widgets::dim(theme));
    let head = wordmark.width() + version.width();
    let room = (area.width as usize).saturating_sub(head + badge_width + 1);
    let project = format::truncate_middle(&format::home_path(&app.root), room);
    let left = Line::from(vec![
        wordmark,
        version,
        Span::styled(project, widgets::text(theme)),
    ]);
    f.render_widget(Paragraph::new(left).style(background), area);
    render_right(f, area, vec![badge, Span::raw(" ")], background);
}

/// Bottom bar: the input line in SEARCH / PATH, otherwise the event chip, its phrase and the
/// global lifecycle hints.
pub fn draw_bottom(f: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let background = Style::default().bg(theme.bar_bg);
    match &app.mode {
        Mode::Search(input) => draw_input(
            f, area, theme, "SEARCH", theme.cyan, "query", input, background,
        ),
        Mode::Path(input) => draw_input(
            f, area, theme, "PATH", theme.blue, "plan", input, background,
        ),
        _ => draw_message(f, area, app, theme, background),
    }
}

fn draw_message(f: &mut Frame, area: Rect, app: &App, theme: &Theme, background: Style) {
    let entries = keymap::global_hints();
    let mut hints = hint_spans(theme, &entries);
    let width = area.width as usize;
    // Keep the normal status whole by tightening hint gaps before shortening text.
    if Line::raw(&app.message.text).width() + width_of(&hints) + 5 > width {
        hints = spaced_hint_spans(theme, &entries, " ");
    }
    let hints_width = width_of(&hints);
    // leading space, chip, space, phrase, two-cell gap before the hints
    let mut room = width.saturating_sub(hints_width + 5);
    let show_hints = room >= 12;
    if !show_hints {
        room = width.saturating_sub(3);
    }
    let phrase = format::truncate_end(&app.message.text, room);
    let left = Line::from(vec![
        Span::raw(" "),
        widgets::chip_span(theme, app.message.chip),
        Span::styled(format!(" {phrase}"), widgets::text(theme)),
    ]);
    f.render_widget(Paragraph::new(left).style(background), area);
    if show_hints {
        render_right(f, area, hints, background);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_input(
    f: &mut Frame,
    area: Rect,
    theme: &Theme,
    mode: &str,
    mode_color: ratatui::style::Color,
    submit_word: &str,
    input: &Input,
    background: Style,
) {
    let hints = hint_spans(theme, &[("↵", submit_word), ("esc", "cancel")]);
    let hints_width = width_of(&hints);
    let prompt = format!(" {mode} ▸ ");
    let prompt_width = prompt.chars().count();
    let width = area.width as usize;
    let show_hints = width >= prompt_width + hints_width + 12;
    let reserved = prompt_width + 1 + if show_hints { hints_width + 1 } else { 0 };
    // cells for the text itself, the cursor glyph takes one more
    let text_cells = width.saturating_sub(reserved).max(1);
    let chars: Vec<char> = input.text.chars().collect();
    let cursor = input.cursor.min(chars.len());
    // one cell stays for the character after the cursor, so editing mid-text shows both sides
    let start = (cursor + 1).saturating_sub(text_cells);
    let before: String = chars[start..cursor].iter().collect();
    let after: String = chars[cursor..]
        .iter()
        .take(text_cells - (cursor - start))
        .collect();
    let line = Line::from(vec![
        Span::styled(
            prompt,
            Style::default().fg(mode_color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(before, widgets::text(theme)),
        Span::styled(CURSOR, Style::default().fg(theme.accent)),
        Span::styled(after, widgets::text(theme)),
    ]);
    f.render_widget(Paragraph::new(line).style(background), area);
    if show_hints {
        render_right(f, area, hints, background);
    }
    let column = (prompt_width + cursor - start) as u16;
    f.set_cursor_position((area.x + column.min(area.width.saturating_sub(1)), area.y));
}

#[cfg(test)]
mod tests {
    use super::super::super::app::{Chip, Message, Mode};
    use super::super::super::theme::fallback;
    use super::super::state::fixtures::{absent, running, screen, search, terminal, NARROW, WIDE};
    use super::*;

    #[test]
    fn fit_spans_cuts_the_first_overflowing_span() {
        let spans = vec![Span::raw("abcd"), Span::raw("efgh"), Span::raw("ijkl")];
        let fitted = fit_spans(spans, 6);
        let shown: String = fitted.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(shown, "abcde…");
        let fitted = fit_spans(vec![Span::raw("abcd")], 4);
        assert_eq!(fitted.len(), 1);
    }

    #[test]
    fn top_bar_shows_wordmark_version_project_and_badge_at_both_sizes() {
        let (_dir, app) = absent();
        for (w, h) in [NARROW, WIDE] {
            let shown = screen(&mut terminal(w, h), &app);
            let top = shown.lines().next().unwrap();
            assert!(top.starts_with(" LORENGINE  v"), "{top}");
            assert!(top.contains(&format!("v{}", app.version)), "{top}");
            assert!(top.trim_end().ends_with("[ NORMAL ]"), "{top}");
            assert_eq!(top.matches("[ NORMAL ]").count(), 1);
        }
    }

    #[test]
    fn top_bar_middle_truncates_a_long_project_path() {
        let (_dir, mut app) = absent();
        app.root = std::path::PathBuf::from(format!("/very/{}/deep/project", "long/".repeat(30)));
        let shown = screen(&mut terminal(NARROW.0, NARROW.1), &app);
        let top = shown.lines().next().unwrap();
        assert!(top.contains('…') && top.contains("project"), "{top}");
        assert!(top.ends_with("[ NORMAL ] "), "{top}");
    }

    #[test]
    fn bottom_bar_has_chip_phrase_and_global_hints() {
        let (_dir, app) = absent();
        let shown = screen(&mut terminal(NARROW.0, NARROW.1), &app);
        let bottom = shown.lines().last().unwrap();
        assert!(
            bottom.starts_with(" ○ opened · daemon absent · nothing started"),
            "{bottom}"
        );
        assert!(bottom.contains("nothing started"), "{bottom}");
        assert!(
            bottom.ends_with("s start  t stop  l lock  u unlock  m memory  ? help  q quit "),
            "{bottom}"
        );
    }

    #[test]
    fn bottom_bar_truncates_a_long_phrase_and_keeps_the_hints() {
        let (_dir, mut app) = running();
        app.message = Message::new(
            Chip::Pending,
            "1 hit · semantic: bootstrap — feature hashing does not establish sentence-embedding retrieval; lexical-only results",
        );
        let shown = screen(&mut terminal(NARROW.0, NARROW.1), &app);
        let bottom = shown.lines().last().unwrap();
        assert!(
            bottom.starts_with(" ◐ 1 hit · semantic: bootstrap"),
            "{bottom}"
        );
        assert!(bottom.contains('…'), "{bottom}");
        assert!(bottom.ends_with("? help q quit "), "{bottom}");
        assert!(!bottom.contains("lexical-only"), "{bottom}");
    }

    #[test]
    fn search_mode_bar_is_the_input_line_with_cursor_and_two_hints() {
        let (_dir, app) = search("where is the daemon socket bound");
        for (w, h) in [NARROW, WIDE] {
            let mut term = terminal(w, h);
            let shown = screen(&mut term, &app);
            let top = shown.lines().next().unwrap();
            assert_eq!(top.matches("[ SEARCH ]").count(), 1, "{top}");
            let bottom = shown.lines().last().unwrap();
            assert!(
                bottom.starts_with(" SEARCH ▸ where is the daemon socket bound▏"),
                "{bottom}"
            );
            assert!(bottom.ends_with("↵ query  esc cancel "), "{bottom}");
            // the cursor sits on the ▏ cell
            let col = " SEARCH ▸ where is the daemon socket bound".chars().count() as u16;
            term.backend_mut().assert_cursor_position((col, h - 1));
        }
    }

    #[test]
    fn path_mode_bar_windows_long_text_around_the_cursor() {
        let (_dir, mut app) = absent();
        let mut input = Input::default();
        for c in "x".repeat(300).chars() {
            input.insert(c);
        }
        input.left();
        app.mode = Mode::Path(input);
        let shown = screen(&mut terminal(NARROW.0, NARROW.1), &app);
        let bottom = shown.lines().last().unwrap();
        assert!(bottom.starts_with(" PATH ▸ xxxx"), "{bottom}");
        assert!(bottom.ends_with("↵ plan  esc cancel "), "{bottom}");
        assert!(bottom.contains("x▏x "), "{bottom}");
        assert!(shown.lines().next().unwrap().contains("[ PATH ]"));
    }

    #[test]
    fn badge_colours_follow_the_mode() {
        let theme = fallback();
        assert_eq!(
            widgets::mode_badge(&theme, &Mode::Search(Input::default()))
                .style
                .bg,
            Some(theme.cyan)
        );
        assert_eq!(
            widgets::mode_badge(&theme, &Mode::Path(Input::default()))
                .style
                .bg,
            Some(theme.blue)
        );
        assert_eq!(
            widgets::mode_badge(&theme, &Mode::Help).style.bg,
            Some(theme.accent)
        );
        assert_eq!(
            widgets::mode_badge(&theme, &Mode::Normal).style.bg,
            Some(theme.badge_bg)
        );
    }
}
