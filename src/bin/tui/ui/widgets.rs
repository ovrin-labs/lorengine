//! Shared drawing helpers: pane frame, key/value rows, badge, chip, bar, input line.
use super::super::app::{Chip, Input, Mode, Pane, RowKind};
use super::super::keymap;
use super::super::theme::Theme;
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType},
};

/// Superscript number and title of a pane (`¹` `state`).
pub fn pane_label(pane: Pane) -> (&'static str, &'static str) {
    match pane {
        Pane::State => ("¹", "state"),
        Pane::Job => ("²", "job"),
        Pane::Plan => ("³", "plan"),
        Pane::Results => ("⁴", "results"),
        Pane::Source => ("⁵", "source"),
    }
}

pub fn border_style(theme: &Theme, focused: bool) -> Style {
    Style::default().fg(if focused { theme.accent } else { theme.muted })
}

/// Text style of a tab title: accent when focused, bright otherwise.
pub fn title_style(theme: &Theme, focused: bool) -> Style {
    if focused {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.fg_bright)
    }
}

pub fn dim(theme: &Theme) -> Style {
    Style::default().fg(theme.fg_dim)
}

pub fn text(theme: &Theme) -> Style {
    Style::default().fg(theme.fg)
}

pub fn muted(theme: &Theme) -> Style {
    Style::default().fg(theme.muted)
}

pub fn selected_style(theme: &Theme) -> Style {
    Style::default().bg(theme.selection).fg(theme.accent)
}

/// Rounded pane frame: `─┐ ¹state ┌` top tab (focus marker `▸` replaces the padding), extra
/// tabs after it, an optional right-aligned tab, and `┘k word└` hint tabs along the bottom.
pub fn pane_block<'a>(
    theme: &Theme,
    pane: Pane,
    focused: bool,
    extra_tabs: Vec<Vec<Span<'a>>>,
    right: Option<Vec<Span<'a>>>,
) -> Block<'a> {
    let (number, title) = pane_label(pane);
    named_pane_block(
        theme,
        &format!("{number}{title}"),
        focused,
        extra_tabs,
        right,
        keymap::pane_hints(pane),
    )
}

/// Alternate content in the accepted frame, with that view's own read-only hints.
pub fn named_pane_block<'a>(
    theme: &Theme,
    title: &str,
    focused: bool,
    extra_tabs: Vec<Vec<Span<'a>>>,
    right: Option<Vec<Span<'a>>>,
    hints: Vec<(&'a str, &'a str)>,
) -> Block<'a> {
    let border = border_style(theme, focused);
    let label = if focused {
        format!("▸{title} ")
    } else {
        format!(" {title} ")
    };
    let mut top = vec![
        Span::styled("─┐", border),
        Span::styled(label, title_style(theme, focused)),
        Span::styled("┌", border),
    ];
    for tab in extra_tabs {
        top.push(Span::styled("─┐", border));
        top.extend(tab);
        top.push(Span::styled("┌", border));
    }
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title_top(Line::from(top));
    if let Some(tab) = right {
        let mut spans = vec![Span::styled("┐ ", border)];
        spans.extend(tab);
        spans.push(Span::styled(" ┌─", border));
        block = block.title_top(Line::from(spans).right_aligned());
    }
    if !hints.is_empty() {
        let mut bottom = vec![Span::styled("─", border)];
        for (key, word) in hints {
            bottom.push(Span::styled("┘", border));
            bottom.push(Span::styled(key, Style::default().fg(theme.accent)));
            bottom.push(Span::styled(format!(" {word}"), dim(theme)));
            bottom.push(Span::styled("└", border));
        }
        block = block.title_bottom(Line::from(bottom));
    }
    block
}

/// `label  value` row; labels are 10 cells wide plus one separating space.
pub fn kv<'a>(theme: &Theme, label: &str, value: Vec<Span<'a>>) -> Line<'a> {
    let mut spans = vec![Span::styled(format!("{label:<10} "), dim(theme))];
    spans.extend(value);
    Line::from(spans)
}

pub fn chip_color(theme: &Theme, chip: Chip) -> Color {
    match chip {
        Chip::Ok => theme.green,
        Chip::Pending => theme.orange,
        Chip::Off => theme.muted,
        Chip::Info => theme.accent,
        Chip::Err => theme.red,
    }
}

pub fn chip_span(theme: &Theme, chip: Chip) -> Span<'static> {
    Span::styled(
        chip.glyph().to_string(),
        Style::default().fg(chip_color(theme, chip)),
    )
}

pub fn badge<'a>(label: impl Into<std::borrow::Cow<'a, str>>, bg: Color, fg: Color) -> Span<'a> {
    Span::styled(
        label,
        Style::default().bg(bg).fg(fg).add_modifier(Modifier::BOLD),
    )
}

pub fn kind_color(theme: &Theme, kind: RowKind) -> Color {
    match kind {
        RowKind::Authority => theme.accent,
        RowKind::Anchor => theme.fg_bright,
        RowKind::Evidence => theme.cyan,
        RowKind::Neighbor => theme.blue,
    }
}

/// Mode badge text and colours, e.g. `[ SEARCH ]`.
pub fn mode_badge(theme: &Theme, mode: &Mode) -> Span<'static> {
    let (label, bg, fg) = match mode {
        Mode::Normal => ("NORMAL", theme.badge_bg, theme.fg_bright),
        Mode::Search(_) => ("SEARCH", theme.cyan, theme.bar_bg),
        Mode::Path(_) => ("PATH", theme.blue, theme.bar_bg),
        Mode::Confirm(_) => ("CONFIRM", theme.red, theme.bar_bg),
        Mode::Help => ("HELP", theme.accent, theme.bar_bg),
    };
    badge(format!("[ {label} ]"), bg, fg)
}

/// Five-cell score bar as spans: filled cells in accent, empty in muted.
pub fn bar_spans(theme: &Theme, score: f32) -> Vec<Span<'static>> {
    let filled = (score.clamp(0.0, 1.0) * 5.0).round() as usize;
    vec![
        Span::styled("▰".repeat(filled), Style::default().fg(theme.accent)),
        Span::styled("▱".repeat(5 - filled), Style::default().fg(theme.muted)),
    ]
}

/// Input line `prompt text` windowed to `width` cells; returns the line and the cursor column.
pub fn input_line(theme: &Theme, prompt: &str, input: &Input, width: u16) -> (Line<'static>, u16) {
    let prompt_width = prompt.chars().count();
    let avail = (width as usize).saturating_sub(prompt_width).max(1);
    let chars: Vec<char> = input.text.chars().collect();
    let start = if input.cursor >= avail {
        input.cursor + 1 - avail
    } else {
        0
    };
    let visible: String = chars.iter().skip(start).take(avail).collect();
    let column = (prompt_width + input.cursor - start) as u16;
    let line = Line::from(vec![
        Span::styled(prompt.to_string(), Style::default().fg(theme.accent)),
        Span::styled(visible, text(theme)),
    ]);
    (line, column)
}

#[cfg(test)]
mod tests {
    use super::super::super::theme::fallback;
    use super::*;

    #[test]
    fn input_line_windows_long_text_around_the_cursor() {
        let theme = fallback();
        let mut input = Input::default();
        for c in "abcdefghijklmnopqrstuvwxyz".chars() {
            input.insert(c);
        }
        let (line, col) = input_line(&theme, "/ ", &input, 12);
        let shown: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(
            shown.chars().count(),
            11,
            "the cursor cell stays inside the width"
        );
        assert!(shown.ends_with('z'));
        assert_eq!(col, 11);
        input.home();
        let (line, col) = input_line(&theme, "/ ", &input, 12);
        assert!(line.spans[1].content.starts_with('a'));
        assert_eq!(col, 2);
    }

    #[test]
    fn labels_and_badges() {
        assert_eq!(pane_label(Pane::Results), ("⁴", "results"));
        let theme = fallback();
        assert_eq!(mode_badge(&theme, &Mode::Normal).content, "[ NORMAL ]");
        assert_eq!(mode_badge(&theme, &Mode::Help).content, "[ HELP ]");
        assert_eq!(chip_span(&theme, Chip::Err).content, "✕");
    }
}
