//! Source in the existing fifth pane. Reads arrive only through the core's guarded opener.
use super::super::{app::Pane, format, theme::Theme, ui::widgets};
use super::{
    answers::{self, date, standing, wrap, wrap_exact},
    view::View,
};
use lorengine::query_stores::{SourceComparison, SourceLocation};
use ratatui::{layout::Rect, text::Line, widgets::Paragraph, Frame};

/// Present the core-resolved locator; never interpret a raw anchor here.
pub fn identity(path: &str, location: &SourceLocation) -> String {
    match location {
        SourceLocation::Lines { start, end } if start == end => format!("{path}:{start}"),
        SourceLocation::Lines { start, end } => format!("{path}:{start}–{end}"),
        SourceLocation::Segment { id } => format!("{path} · segment {id}"),
        SourceLocation::JsonLine {
            line,
            pointer: None,
        } => format!("{path} · record {line}"),
        SourceLocation::JsonLine {
            line,
            pointer: Some(pointer),
        } => format!("{path} · record {line} · field {pointer}"),
        SourceLocation::JsonPointer { pointer } => format!("{path} · field {pointer}"),
        SourceLocation::JsonRecord { id } => format!("{path} · record {id}"),
    }
}

pub fn draw(f: &mut Frame, area: Rect, view: &View, theme: &Theme) {
    if view.pending.is_some() {
        let block = widgets::named_pane_block(
            theme,
            "⁵source",
            view.focus == Pane::Source,
            Vec::new(),
            None,
            Vec::new(),
        );
        let inner = block.inner(area);
        f.render_widget(block, area);
        f.render_widget(
            Paragraph::new(if view.source.is_some() || view.source_failed {
                "Previous selection"
            } else {
                "No selection"
            })
            .style(widgets::dim(theme)),
            inner,
        );
        return;
    }
    let Some(hit) = view
        .answer
        .as_ref()
        .and_then(|answer| answer.hits.get(view.selected))
        .filter(|_| view.source.is_some() || view.source_failed)
    else {
        draw_selected(f, area, view, theme, None);
        return;
    };
    draw_selected(
        f,
        area,
        view,
        theme,
        Some(Selection {
            passage: &hit.passage,
            store: hit.store.name(),
            excerpt: &hit.excerpt,
            projection: view.source.as_ref(),
        }),
    );
}

pub struct Selection<'a> {
    pub passage: &'a lorengine::query_stores::Passage,
    pub store: &'a str,
    pub excerpt: &'a str,
    pub projection: Option<&'a lorengine::query_stores::SourceProjection>,
}

pub fn draw_selected(
    f: &mut Frame,
    area: Rect,
    view: &View,
    theme: &Theme,
    selected: Option<Selection<'_>>,
) {
    let frame = widgets::named_pane_block(
        theme,
        "⁵source",
        view.focus == Pane::Source,
        Vec::new(),
        None,
        vec![
            ("j/k", "scroll"),
            ("g/G", "ends"),
            (
                "Esc",
                if view.candidates.is_some() {
                    "pair"
                } else {
                    "answers"
                },
            ),
        ],
    );
    let inner = frame.inner(area);
    f.render_widget(frame, area);
    let Some(selected) = selected else {
        f.render_widget(
            Paragraph::new("No selection").style(widgets::text(theme)),
            inner,
        );
        return;
    };
    let p = selected.passage;
    let mut metadata = vec![
        if p.reference.is_empty() {
            "reference unknown".into()
        } else {
            p.reference.clone()
        },
        selected.projection.map_or_else(
            || answers::source_identity(p),
            |source| identity(&p.path, &source.location),
        ),
        format!(
            "{} · {} · {} · {}",
            selected.store,
            if p.kind.is_empty() {
                "kind unknown"
            } else {
                &p.kind
            },
            date(p),
            standing(p)
        ),
        format!(
            "Source comparison {}{}",
            match selected.projection.map(|s| s.comparison) {
                Some(SourceComparison::Same) => "Same",
                Some(SourceComparison::Changed) => "Changed",
                Some(SourceComparison::Unknown) | None => "Unknown",
            },
            if selected.projection.is_some_and(|s| s.truncated) {
                " · passage truncated"
            } else {
                ""
            }
        ),
    ];
    if view.candidates.is_none() && view.answer_previous {
        metadata.insert(0, "Previous selection".into());
    }
    // Preserve the complete locator in memory; arrows move the metadata viewport by cells.
    let maximum = metadata
        .iter()
        .map(|s| Line::raw(format::safe(s)).width())
        .max()
        .unwrap_or(0)
        .saturating_sub(inner.width as usize);
    view.source_column_max.set(maximum);
    for row in &mut metadata {
        let safe = format::safe(row);
        let line = Line::raw(safe);
        let mut used = 0;
        let mut visible = String::new();
        for grapheme in line.styled_graphemes(widgets::text(theme)) {
            if used >= view.source_column.min(maximum) {
                visible.push_str(grapheme.symbol);
            }
            used += ratatui::text::Span::raw(grapheme.symbol).width();
        }
        *row = visible;
    }
    let mut top: Vec<Line> = metadata.into_iter().map(Line::raw).collect();
    top.push(Line::raw(""));
    let top_height = (top.len() as u16).min(inner.height);
    f.render_widget(
        Paragraph::new(top).style(widgets::text(theme)),
        Rect {
            height: top_height,
            ..inner
        },
    );
    let body = Rect {
        y: inner.y + top_height,
        height: inner.height.saturating_sub(top_height),
        ..inner
    };
    let mut rows = Vec::new();
    if selected
        .projection
        .is_some_and(|s| s.comparison == SourceComparison::Changed)
    {
        rows.extend(wrap(
            "Source changed since this answer",
            body.width,
            widgets::text(theme),
        ));
        rows.extend(wrap("Indexed passage", body.width, widgets::dim(theme)));
        rows.extend(text_rows(
            selected.excerpt,
            body.width,
            widgets::text(theme),
        ));
        rows.extend(wrap("Current source", body.width, widgets::dim(theme)));
    }
    if let Some((projection, text)) = selected
        .projection
        .and_then(|source| source.text.as_ref().map(|text| (source, text)))
    {
        match &projection.location {
            SourceLocation::Lines { start, .. } => {
                for (i, line) in text.lines().enumerate() {
                    let number = *start as usize + i;
                    let style = if number == p.line as usize {
                        widgets::selected_style(theme)
                    } else {
                        widgets::text(theme)
                    };
                    let gutter = format!(
                        "{}{number:>3}  ",
                        if number == p.line as usize { ">" } else { " " }
                    );
                    let indent = " ".repeat(Line::raw(&gutter).width());
                    let width = body.width.saturating_sub(indent.len() as u16);
                    for (j, piece) in wrap_exact(&format::safe(line), width)
                        .into_iter()
                        .enumerate()
                    {
                        let lead = if j == 0 { &gutter } else { &indent };
                        rows.push(Line::styled(format!("{lead}{piece}"), style));
                    }
                }
            }
            _ => rows.extend(text_rows(text, body.width, widgets::text(theme))),
        }
    } else {
        rows.extend(wrap("Source unavailable", body.width, widgets::text(theme)));
        if !selected
            .projection
            .is_some_and(|s| s.comparison == SourceComparison::Changed)
        {
            rows.extend(wrap("Indexed passage", body.width, widgets::dim(theme)));
            rows.extend(text_rows(
                selected.excerpt,
                body.width,
                widgets::text(theme),
            ));
        }
    }
    let maximum = rows.len().saturating_sub(1);
    let scroll = view.source_scroll.get().min(maximum);
    view.source_scroll.set(scroll);
    view.source_max.set(maximum);
    f.render_widget(
        Paragraph::new(
            rows.into_iter()
                .skip(scroll)
                .take(body.height as usize)
                .collect::<Vec<_>>(),
        ),
        body,
    );
}

/// Unnumbered source text (segments, pointers, indexed passages), wrapped for display only.
fn text_rows(text: &str, width: u16, style: ratatui::style::Style) -> Vec<Line<'static>> {
    format::safe(text)
        .split('\n')
        .flat_map(|line| wrap_exact(line, width))
        .map(|row| Line::styled(row, style))
        .collect()
}
