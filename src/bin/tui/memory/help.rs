//! Memory help in the accepted full-canvas detail surface.
use super::super::{theme::Theme, ui::widgets};
use ratatui::{
    layout::Rect,
    text::Line,
    widgets::{Clear, Paragraph},
    Frame,
};

pub fn draw(f: &mut Frame, area: Rect, view: &super::view::View, theme: &Theme) {
    f.render_widget(Clear, area);
    let block = widgets::named_pane_block(
        theme,
        "Memory help",
        true,
        Vec::new(),
        None,
        vec![("? / Esc / q", "close help")],
    );
    let inner = block.inner(area);
    f.render_widget(block, area);
    let keys: &[(&str, &str)] = if view.candidates.is_some() {
        &[
            ("m", "index / memory"),
            ("4/5, Tab", "candidates / source"),
            ("j/k, arrows", "select or scroll"),
            ("PgUp/PgDn", "scroll page"),
            ("/", "edit since date"),
            ("r", "reread candidates"),
            ("[/]", "statement / rule"),
            ("Enter", "open selected original"),
            ("g/G", "first / last"),
            ("Left/Right", "source locator"),
            ("Esc", "pair / memory"),
            ("q", "quit (normal mode)"),
            ("Ctrl-C", "quit / cancel input"),
        ]
    } else {
        &[
            ("m", "index / memory"),
            ("1–5, Tab", "focus pane"),
            ("j/k, arrows", "select or scroll"),
            ("Space", "select store"),
            ("/", "ask in free words"),
            ("Enter", "apply / open source"),
            ("f", "edit filters"),
            ("z", "clear explicit filters"),
            ("h", "full store health details"),
            ("r", "reread; never rebuild"),
            ("X", "contradiction candidates"),
            ("+", "show 20 more"),
            ("s", "save sources for an agent"),
            ("g/G", "first / last"),
            ("Esc", "return or cancel"),
            ("q", "quit (normal mode)"),
            ("Ctrl-C", "quit / cancel input"),
        ]
    };
    let mut rows: Vec<Line> = keys
        .iter()
        .map(|(key, action)| Line::raw(format!("{key:<14}{action}")))
        .collect();
    rows.push(Line::raw(""));
    rows.push(Line::raw("Reads never start a model or daemon."));
    rows.push(Line::raw(
        "s writes one file in the state folder's handoff; his own words travel as locators only.",
    ));
    let rows: Vec<_> = rows
        .iter()
        .flat_map(|line| super::answers::wrap(&line.to_string(), inner.width, widgets::text(theme)))
        .collect();
    let maximum = rows.len().saturating_sub(inner.height as usize);
    view.help_max.set(maximum);
    let scroll = view.help_scroll.get().min(maximum);
    view.help_scroll.set(scroll);
    f.render_widget(
        Paragraph::new(
            rows.into_iter()
                .skip(scroll)
                .take(inner.height as usize)
                .collect::<Vec<_>>(),
        )
        .style(widgets::text(theme)),
        inner,
    );
}
