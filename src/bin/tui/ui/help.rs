//! Help overlay: every key by group, generated from `keymap::HELP` (the same table that renders
//! the border hints). `ui/mod.rs` centres the rectangle (76×10 / 110×10) and clears behind it.
use super::super::app::App;
use super::super::keymap;
use super::super::theme::Theme;
use super::shell::fit_spans;
use super::widgets;
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Paragraph},
    Frame,
};

/// Cells between two entries of one group.
const GAP: &str = "     ";

/// `  <group>   <keys> <text>     <keys> <text> …`, cut to `width` cells.
pub fn group_line<'a>(theme: &Theme, name: &'static str, width: usize) -> Line<'a> {
    let mut spans = vec![Span::styled(
        format!("  {name:<9}  "),
        Style::default()
            .fg(theme.fg_bright)
            .add_modifier(Modifier::BOLD),
    )];
    for (i, entry) in keymap::group(name).into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(GAP));
        }
        spans.push(Span::styled(entry.keys, Style::default().fg(theme.accent)));
        spans.push(Span::styled(
            format!(" {}", entry.text),
            widgets::text(theme),
        ));
    }
    Line::from(fit_spans(spans, width))
}

fn hint_tab<'a>(theme: &Theme, border: Style, key: &'a str, word: &'a str) -> [Span<'a>; 4] {
    [
        Span::styled("┘", border),
        Span::styled(key, Style::default().fg(theme.accent)),
        Span::styled(format!(" {word}"), widgets::dim(theme)),
        Span::styled("└", border),
    ]
}

pub fn draw(f: &mut Frame, area: Rect, _app: &App, theme: &Theme) {
    let border = widgets::border_style(theme, true);
    let top = Line::from(vec![
        Span::styled("─┐", border),
        Span::styled("▸help ", widgets::title_style(theme, true)),
        Span::styled("┌", border),
        Span::styled("─┐", border),
        Span::styled(" keys ", Style::default().fg(theme.fg_bright)),
        Span::styled("┌", border),
    ]);
    let mut bottom = vec![Span::styled("─", border)];
    bottom.extend(hint_tab(theme, border, "?", "close"));
    bottom.extend(hint_tab(theme, border, "esc", "close"));
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title_top(top)
        .title_bottom(Line::from(bottom));
    let inner = block.inner(area);
    let width = inner.width as usize;
    let lines: Vec<Line> = keymap::GROUPS
        .iter()
        .map(|name| group_line(theme, name, width))
        .collect();
    f.render_widget(Paragraph::new(lines).block(block), area);
}

#[cfg(test)]
mod tests {
    use super::super::super::theme::fallback;
    use super::super::state::fixtures::{
        assert_no_raw_output, help, screen, terminal, NARROW, WIDE,
    };
    use super::*;

    fn row_with(shown: &str, needle: &str) -> String {
        shown
            .lines()
            .find(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no row with {needle:?}:\n{shown}"))
            .to_string()
    }

    #[test]
    fn help_overlay_lists_every_group_with_its_keys_at_both_sizes() {
        let (_dir, app) = help();
        for ((w, h), expected_width) in [(NARROW, 76usize), (WIDE, 110usize)] {
            let shown = screen(&mut terminal(w, h), &app);
            assert_no_raw_output(&shown);
            let top = shown.lines().next().unwrap();
            assert_eq!(top.matches("[ HELP ]").count(), 1, "{top}");
            let title_row = shown
                .lines()
                .find(|l| l.contains("▸help "))
                .expect("overlay title");
            assert!(title_row.contains("╭─┐▸help ┌─┐ keys ┌"), "{title_row}");
            let start = title_row.find("╭─┐▸help").unwrap();
            let end = title_row.rfind('╮').unwrap() + '╮'.len_utf8();
            let frame_width = title_row[start..end].chars().count();
            assert_eq!(frame_width, expected_width, "{title_row}");
            let hints = shown
                .lines()
                .find(|l| l.contains("┘? close└┘esc close└"))
                .expect("hint tabs");
            assert!(hints.contains("╰─┘? close└┘esc close└"), "{hints}");
            for group in keymap::GROUPS {
                assert!(
                    shown.contains(&format!("│  {group:<9}  ")),
                    "{w}x{h} overlay misses group {group}:\n{shown}"
                );
            }
            // the panes and the bottom bar remain around the overlay; the centred rectangle from
            // `ui::overlay` covers the ⁵source title tab at both sizes, as the §4.4 frames show
            for tab in ["¹state", "²job", "³plan", "⁴results"] {
                assert!(shown.contains(tab), "{tab}");
            }
            assert!(shown.lines().last().unwrap().ends_with("? help  q quit "));
        }
    }

    #[test]
    fn wide_overlay_shows_the_whole_navigate_row_narrow_cuts_it() {
        let (_dir, app) = help();
        let wide = screen(&mut terminal(WIDE.0, WIDE.1), &app);
        let navigate = row_with(&wide, "  navigate   ");
        assert!(
            navigate.contains("⇥ / ⇧⇥ next, previous pane     1-5 focus pane     j k ↓ ↑ move     g G ⇱ ⇲ ends     ⇞ ⇟ page"),
            "{navigate}"
        );
        let narrow = screen(&mut terminal(NARROW.0, NARROW.1), &app);
        let navigate = row_with(&narrow, "  navigate   ");
        assert!(
            navigate.contains("⇥ / ⇧⇥ next, previous pane     1-5 focus pane"),
            "{navigate}"
        );
        assert!(navigate.contains('…'), "{navigate}");
        let view = row_with(&narrow, "  view       ");
        assert!(
            view.contains("? help     esc close     ^L redraw     q quit"),
            "{view}"
        );
    }

    #[test]
    fn group_lines_use_accent_keys_and_fit_the_width() {
        let theme = fallback();
        let line = group_line(&theme, "lifecycle", 200);
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(
            text,
            "  lifecycle  s start (YES)     t stop (YES)     l lock off (YES)     u unlock (YES)"
        );
        assert_eq!(line.spans[1].style.fg, Some(theme.accent));
        assert_eq!(line.spans[1].content, "s");
        let short = group_line(&theme, "lifecycle", 30);
        assert_eq!(short.width(), 30);
    }
}
