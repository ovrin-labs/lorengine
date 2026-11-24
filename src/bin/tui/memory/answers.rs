//! Answer blocks and source identities, in the shared core's order.
use super::super::{app::Pane, format, theme::Theme, ui::widgets};
use super::view::View;
use lorengine::query_stores::{ask::Hit, Passage};
use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use std::ops::Range;

pub fn source_identity(p: &Passage) -> String {
    // A worker's session reference carries no transcript path (OD-2026-10-29-03).
    if p.path.is_empty() && p.kind == "reference" {
        return format!("session {} · record {}", p.reference, p.line);
    }
    super::source::identity(
        &p.path,
        &lorengine::query_stores::source::passage_location(p),
    )
}

pub fn date(p: &Passage) -> String {
    match (&p.date, &p.date_end) {
        (Some(a), Some(b)) if a != b => format!("{a}..{b}"),
        (Some(a), _) => a.clone(),
        _ => "unknown".into(),
    }
}
pub fn standing(p: &Passage) -> &str {
    if p.standing.is_empty() {
        "standing unknown"
    } else {
        &p.standing
    }
}

/// Grapheme-aware cell wrapping. The same rows drive drawing and scrolling, so a source
/// identity is never shortened and wide/combining characters cannot shift the viewport.
pub fn wrap(text: &str, width: u16, style: Style) -> Vec<Line<'static>> {
    let width = usize::from(width.max(1));
    let mut out = Vec::new();
    for text in format::safe(text).split('\n') {
        let line = Line::raw(text);
        let mut row = String::new();
        let mut used = 0;
        for grapheme in line.styled_graphemes(style) {
            let cells = Span::raw(grapheme.symbol).width();
            if used > 0 && used + cells > width {
                out.push(Line::styled(std::mem::take(&mut row), style));
                used = 0;
            }
            row.push_str(grapheme.symbol);
            used += cells;
        }
        out.push(Line::styled(row, style));
    }
    out
}

/// Display-only wrap of one source line: breaks fall between words, whitespace stays at the
/// end of the row it follows, and only a word wider than the row splits by graphemes. The
/// rows joined again equal the input exactly.
pub fn wrap_exact(text: &str, width: u16) -> Vec<String> {
    let width = usize::from(width.max(1));
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut used = 0;
    let mut rest = text;
    while !rest.is_empty() {
        let space = rest.starts_with(char::is_whitespace);
        let end = rest
            .find(|c: char| c.is_whitespace() != space)
            .unwrap_or(rest.len());
        let (token, tail) = rest.split_at(end);
        rest = tail;
        let cells = Line::raw(token).width();
        if space || used + cells <= width {
            row.push_str(token);
            used += cells;
            continue;
        }
        if used > 0 {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        if cells <= width {
            row.push_str(token);
            used = cells;
            continue;
        }
        for grapheme in Line::raw(token).styled_graphemes(Style::default()) {
            let cells = Span::raw(grapheme.symbol).width();
            if used > 0 && used + cells > width {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push_str(grapheme.symbol);
            used += cells;
        }
    }
    rows.push(row);
    rows
}

/// Wrap complete words by display cells; only an overlong word is split into graphemes.
pub fn wrap_words(text: &str, width: u16, style: ratatui::style::Style) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut rows = Vec::new();
    for text in super::super::format::safe(text).split('\n') {
        let mut row = String::new();
        let mut used = 0;
        let mut end = 0;
        for word in text.split_whitespace() {
            let start = end
                + text[end..]
                    .find(word)
                    .expect("word is a slice of this line");
            let mut gap = &text[end..start];
            end = start + word.len();
            let word_cells = Line::raw(word).width();
            let mut gap_cells = Line::raw(gap).width();
            if used > 0 && used + gap_cells + word_cells > usize::from(width) {
                rows.push(Line::styled(std::mem::take(&mut row), style));
                used = 0;
                gap = "";
                gap_cells = 0;
            }
            if used == 0 && gap_cells + word_cells > usize::from(width) {
                gap = "";
                gap_cells = 0;
            }
            row.push_str(gap);
            used += gap_cells;
            if word_cells > usize::from(width) {
                let pieces = wrap(word, width, style);
                let last = pieces.len().saturating_sub(1);
                for (i, piece) in pieces.into_iter().enumerate() {
                    if i == last {
                        row = piece.to_string();
                        used = piece.width();
                    } else {
                        rows.push(piece);
                    }
                }
            } else {
                row.push_str(word);
                used += word_cells;
            }
        }
        rows.push(Line::styled(row, style));
    }
    rows
}

fn block(
    hit: &Hit,
    ordinal: usize,
    selected: bool,
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let p = &hit.passage;
    let gutter = format!("{} {ordinal}  ", if selected { ">" } else { " " });
    let indent = " ".repeat(Line::raw(&gutter).width());
    let content_width = width.saturating_sub(indent.len() as u16).max(1);
    let title_style = if selected {
        widgets::selected_style(theme)
    } else {
        widgets::text(theme)
    };
    let fields = [
        (
            format!(
                "{} · {} · {}",
                hit.store.name(),
                if p.kind.is_empty() {
                    "kind unknown"
                } else {
                    &p.kind
                },
                date(p)
            ),
            title_style,
        ),
        (
            format!(
                "{} · {}",
                if p.reference.is_empty() {
                    "reference unknown"
                } else {
                    &p.reference
                },
                standing(p)
            ),
            widgets::text(theme),
        ),
    ];
    let mut rows = Vec::new();
    for (field, style) in fields {
        rows.extend(wrap_words(&field, content_width, style));
    }
    if !p.projects.is_empty() || !p.category.is_empty() {
        let mut tags = Vec::new();
        if !p.projects.is_empty() {
            tags.push(format!("Project {}", p.projects.join(", ")));
        }
        if !p.category.is_empty() {
            tags.push(p.category.clone());
        }
        rows.extend(wrap_words(
            &tags.join(" · "),
            content_width,
            widgets::dim(theme),
        ));
    }
    let mut why = if hit.written_by == "unrecorded" {
        "author not recorded".to_owned()
    } else {
        format!("by {}", hit.written_by)
    };
    if !hit.matched.is_empty() {
        why.push_str(&format!(" · matched {}", hit.matched.join(", ")));
    }
    rows.extend(wrap_words(&why, content_width, widgets::dim(theme)));
    rows.extend(wrap_words(
        &hit.excerpt,
        content_width,
        widgets::text(theme),
    ));
    rows.extend(wrap(
        &source_identity(p),
        content_width,
        widgets::dim(theme),
    ));
    if hit.store == lorengine::query_stores::StoreKind::Sessions && !p.locator.is_empty() {
        rows.extend(wrap(
            &format!("reopen {}", p.locator),
            content_width,
            widgets::dim(theme),
        ));
    }
    for (i, row) in rows.iter_mut().enumerate() {
        row.spans.insert(
            0,
            Span::raw(if i == 0 {
                gutter.clone()
            } else {
                indent.clone()
            }),
        );
    }
    rows.push(Line::raw(""));
    rows
}

fn interpretation(view: &View, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let Some(answer) = &view.answer else {
        return Vec::new();
    };
    let p = &answer.interpretation;
    let stores = p
        .stores
        .iter()
        .filter(|kind| {
            view.session
                .as_ref()
                .is_none_or(|s| s.side.allows_store(**kind))
        })
        .map(|s| s.name())
        .collect::<Vec<_>>()
        .join(", ");
    let project = if p.projects.is_empty() {
        "any".into()
    } else {
        p.projects.join(", ")
    };
    let dates = if p.from.is_some() || p.to.is_some() {
        format!(
            "{} to {}",
            p.from.as_deref().unwrap_or("any"),
            p.to.as_deref().unwrap_or("any")
        )
    } else if !p.dates.is_empty() {
        p.dates.join(", ")
    } else {
        "any".into()
    };
    let kind = if p.kinds.is_empty() {
        "any".into()
    } else {
        p.kinds.join(", ")
    };
    let mut rows = Vec::new();
    for text in [
        format!("Question: {}", answer.asked),
        format!("Stores {stores} · project {project} · dates {dates}"),
        format!(
            "Kind {kind} · order {} · terms {}",
            if p.series { "date" } else { "relevance" },
            p.terms.join(", ")
        ),
    ] {
        rows.extend(wrap_words(&text, width, widgets::dim(theme)));
    }
    rows.push(Line::raw(""));
    rows
}

fn notice_rows(view: &View, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let Some(notice) = view.notice else {
        return Vec::new();
    };
    let mut rows = wrap_words(notice.title(), width, widgets::text(theme));
    if !notice.detail().is_empty() {
        rows.extend(wrap_words(notice.detail(), width, widgets::text(theme)));
    }
    if notice.retry() {
        rows.extend(wrap_words(
            "r retry · select another store",
            width,
            widgets::dim(theme),
        ));
    }
    rows.push(Line::raw(""));
    rows
}

fn draw_loading(f: &mut Frame, inner: Rect, view: &View, theme: &Theme, wide: bool) {
    let mut header = Vec::new();
    if !wide {
        header.extend(wrap_words(
            &format!("Question: {}", view.question),
            inner.width,
            widgets::text(theme),
        ));
    }
    for text in ["Reading stores…", ""] {
        header.extend(wrap_words(text, inner.width, widgets::text(theme)));
    }
    if view.answer.is_some() {
        header.push(Line::styled("Previous answer", widgets::dim(theme)));
    }
    let top = header.len().min(inner.height as usize) as u16;
    f.render_widget(
        Paragraph::new(header),
        Rect {
            height: top,
            ..inner
        },
    );
    let body = Rect {
        y: inner.y + top,
        height: inner.height.saturating_sub(top),
        ..inner
    };
    let mut rows = Vec::new();
    let mut bounds = Vec::new();
    if let Some(answer) = &view.answer {
        for (i, hit) in answer.hits.iter().enumerate() {
            let start = rows.len();
            rows.extend(block(hit, i + 1, i == view.selected, body.width, theme));
            bounds.push(start..rows.len());
        }
    }
    let maximum = rows.len().saturating_sub(body.height as usize);
    let mut scroll = view.answer_scroll.get().min(maximum);
    let resized =
        view.answer_viewport.replace((body.width, body.height)) != (body.width, body.height);
    if resized || view.last_selected.get() != Some(view.selected) {
        if let Some(selected) = bounds.get(view.selected) {
            if selected.start < scroll {
                scroll = selected.start;
            } else if selected.end > scroll + body.height as usize {
                scroll = if selected.len() > body.height as usize {
                    selected.start
                } else {
                    selected.end.saturating_sub(body.height as usize)
                };
            }
        }
        view.last_selected.set(Some(view.selected));
    }
    scroll = scroll.min(maximum);
    view.answer_scroll.set(scroll);
    view.answer_max.set(maximum);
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

pub fn draw(f: &mut Frame, area: Rect, view: &View, theme: &Theme, wide: bool) {
    let frame = widgets::named_pane_block(
        theme,
        "⁴answers",
        view.focus == Pane::Results,
        Vec::new(),
        None,
        if view.pending.is_some() {
            vec![("Esc", "cancel"), ("q", "quit")]
        } else {
            vec![
                ("/", "ask"),
                ("f", "filters"),
                ("Enter", "source"),
                ("s", "save"),
            ]
        },
    );
    let inner = frame.inner(area);
    f.render_widget(frame, area);
    if view.pending.is_some() {
        draw_loading(f, inner, view, theme, wide);
        return;
    }
    let Some(answer) = &view.answer else {
        let mut rows = Vec::new();
        if view.notice.is_some() {
            if !wide && !view.question.is_empty() {
                rows.extend(wrap_words(
                    &format!("Question: {}", view.question),
                    inner.width,
                    widgets::text(theme),
                ));
            }
            rows.extend(notice_rows(view, inner.width, theme));
        } else {
            rows.push(Line::styled(
                "Choose a store, then / ask",
                widgets::text(theme),
            ));
        }
        f.render_widget(Paragraph::new(rows), inner);
        return;
    };
    let private = view.notice == Some(super::notice::Notice::PrivateUnavailable);
    let show_count = !private
        && (!answer.hits.is_empty()
            || view.notice.is_none()
            || matches!(
                view.notice,
                Some(super::notice::Notice::Empty | super::notice::Notice::NoMatches)
            ));
    let pin_notice =
        view.answer_previous || (view.notice.is_some() && !answer.hits.is_empty()) || private;
    let mut pinned = Vec::new();
    if pin_notice && !wide && !private && !view.question.is_empty() {
        pinned.extend(wrap_words(
            &format!("Question: {}", view.question),
            inner.width,
            widgets::text(theme),
        ));
    }
    if pin_notice {
        pinned.extend(notice_rows(view, inner.width, theme));
    }
    if view.answer_previous {
        pinned.push(Line::styled("Previous answer", widgets::dim(theme)));
    }
    if let Some(saved) = &view.saved {
        pinned.extend(wrap(
            &format!("Saved for an agent: {}", saved.display()),
            inner.width,
            widgets::text(theme),
        ));
    }
    let available = inner.height.saturating_sub(u16::from(show_count));
    let top = (pinned.len() as u16).min(available);
    f.render_widget(
        Paragraph::new(pinned),
        Rect {
            height: top,
            ..inner
        },
    );
    let viewport = Rect {
        y: inner.y + top,
        height: available.saturating_sub(top),
        ..inner
    };
    let body_height = viewport.height as usize;
    let mut rows = Vec::new();
    if view.answer_previous {
        if answer.asked != view.question {
            rows.extend(wrap_words(
                &format!("Previous question: {}", answer.asked),
                inner.width,
                widgets::dim(theme),
            ));
        }
    } else if !wide && !private {
        rows.extend(interpretation(view, inner.width, theme));
    }
    if !pin_notice {
        rows.extend(notice_rows(view, inner.width, theme));
    }
    let mut bounds: Vec<Range<usize>> = Vec::new();
    for (i, hit) in answer.hits.iter().enumerate().filter(|_| !private) {
        let start = rows.len();
        rows.extend(block(hit, i + 1, i == view.selected, inner.width, theme));
        bounds.push(start..rows.len());
    }
    let maximum = rows.len().saturating_sub(body_height);
    let mut scroll = view.answer_scroll.get().min(maximum);
    let resized = view
        .answer_viewport
        .replace((viewport.width, viewport.height))
        != (viewport.width, viewport.height);
    if resized || view.last_selected.get() != Some(view.selected) {
        if let Some(selected) = bounds.get(view.selected) {
            if selected.start < scroll {
                scroll = selected.start;
            } else if selected.end > scroll + body_height {
                scroll = if selected.len() > body_height {
                    selected.start
                } else {
                    selected.end.saturating_sub(body_height)
                };
            }
        }
        view.last_selected.set(Some(view.selected));
    }
    scroll = scroll.min(maximum);
    view.answer_scroll.set(scroll);
    view.answer_max.set(maximum);
    f.render_widget(
        Paragraph::new(
            rows.into_iter()
                .skip(scroll)
                .take(body_height)
                .collect::<Vec<_>>(),
        ),
        viewport,
    );
    let extra = if answer.total > answer.hits.len() {
        " · + more"
    } else {
        ""
    };
    let mut count = format!(
        "{} shown / {} {}",
        answer.hits.len(),
        answer.total,
        if answer.total == 1 {
            "match"
        } else {
            "matches"
        }
    );
    if !answer.hits.is_empty() {
        count.push_str(&format!(" · selected {}{extra}", view.selected + 1));
    }
    let count = if view.answer_previous {
        format!("Previous: {count}")
    } else {
        count
    };
    if inner.height > 0 && show_count {
        f.render_widget(
            Paragraph::new(count).style(widgets::muted(theme)),
            Rect {
                y: inner.bottom() - 1,
                height: 1,
                ..inner
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn l04_cell_wrap_preserves_long_source_and_combining_graphemes() {
        let source = format!(
            "/example/{}e\u{301}/界.md:42 # exact locator",
            "long/".repeat(20)
        );
        let rows = wrap(&source, 38, Style::default());
        assert!(rows.iter().all(|r| r.width() <= 38));
        assert_eq!(
            rows.iter()
                .flat_map(|r| r.spans.iter())
                .map(|s| s.content.as_ref())
                .collect::<String>(),
            source
        );
        assert!(rows.len() > 2);
    }
}
