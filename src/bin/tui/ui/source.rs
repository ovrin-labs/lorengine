//! The ⁵source pane: numbered content first, then reference, provenance, receipt and warnings.
use super::super::app::{App, Pane, Row, RowKind};
use super::super::format;
use super::super::theme::Theme;
use super::widgets;
use lorengine::types::{
    AuthorityStanding, ContextReceipt, ModelState, RerankState, SourceKind, SourceLocator,
    SourceStanding,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
    Frame,
};

/// Label column of the metadata blocks (`reference  `, `warnings 2  `).
const LABEL: usize = 12;

pub fn draw(f: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let focused = app.focus == Pane::Source;
    let row = app.query.rows.get(app.query.selected);
    let Some(row) = row else {
        let block = widgets::pane_block(theme, Pane::Source, focused, vec![], None);
        let inner = block.inner(area);
        f.render_widget(block, area);
        f.render_widget(
            Paragraph::new(Line::styled("no selection", widgets::muted(theme))),
            inner,
        );
        return;
    };

    let right = vec![
        Span::styled(
            kind_word(row.kind),
            Style::default().fg(widgets::kind_color(theme, row.kind)),
        ),
        Span::styled(
            format!(" · {}", format::score(row.score)),
            widgets::text(theme),
        ),
    ];
    let right_width: usize = right
        .iter()
        .map(|s| s.content.chars().count())
        .sum::<usize>()
        + 6;
    // corner + `─┐ ⁵source ┌` (10 + 3) + the path tab's `─┐ ` ` ┌`
    let room = (area.width as usize)
        .saturating_sub(14 + 7 + right_width + 1)
        .max(8);
    let title = format!(
        "{}{}",
        format::truncate_middle(&row_path(app, row), room.saturating_sub(10).max(8)),
        range_suffix(row)
    );
    let tab = vec![Span::styled(
        format!(" {title} "),
        widgets::title_style(theme, true),
    )];
    let block = widgets::pane_block(theme, Pane::Source, focused, vec![tab], Some(right));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width < 8 || inner.height == 0 {
        return;
    }

    let wide = super::is_wide(f.area());
    let (content_area, meta_area) = if wide {
        let cols = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(inner);
        (cols[0], Some(cols[1]))
    } else {
        (inner, None)
    };

    let content = content_lines(theme, row);
    let scroll = app.source_scroll;
    match meta_area {
        Some(meta_area) => {
            let frame = Block::default()
                .borders(Borders::LEFT)
                .border_style(widgets::muted(theme));
            let meta_inner = frame.inner(meta_area);
            let meta = meta_lines(
                app,
                theme,
                row,
                (meta_inner.width as usize).saturating_sub(1),
            );
            f.render_widget(frame, meta_area);
            let pad = Rect {
                x: meta_inner.x + 1,
                width: meta_inner.width.saturating_sub(1),
                ..meta_inner
            };
            app.source_max.set(Some(
                max_start(content.len(), content_area.height)
                    .max(max_start(meta.len(), pad.height)),
            ));
            f.render_widget(
                Paragraph::new(window(content, scroll, content_area.height)),
                content_area,
            );
            f.render_widget(Paragraph::new(window(meta, scroll, pad.height)), pad);
        }
        None => {
            let mut all = content;
            all.push(Line::raw(""));
            all.extend(meta_lines(app, theme, row, inner.width as usize));
            app.source_max.set(Some(max_start(all.len(), inner.height)));
            f.render_widget(Paragraph::new(window(all, scroll, inner.height)), inner);
        }
    }
}

/// First row of the last page: the renderer's clamp, shared with `App::scroll_limit`.
fn max_start(len: usize, height: u16) -> usize {
    len.saturating_sub(height as usize)
}

/// Lines from `scroll`, clamped so the last page never scrolls past the end.
fn window(lines: Vec<Line<'static>>, scroll: usize, height: u16) -> Vec<Line<'static>> {
    let start = scroll.min(max_start(lines.len(), height));
    lines
        .into_iter()
        .skip(start)
        .take(height as usize)
        .collect()
}

fn kind_word(kind: RowKind) -> &'static str {
    match kind {
        RowKind::Authority => "AUTHORITY",
        RowKind::Anchor => "ANCHOR",
        RowKind::Evidence => "EVIDENCE",
        RowKind::Neighbor => "NEIGHBOR",
    }
}

fn row_path(app: &App, row: &Row) -> String {
    format::rel_str(&format::safe(&row.file_path), &app.root)
}

fn range_suffix(row: &Row) -> String {
    format::lines(row.snippet.line_start, row.snippet.line_end)
}

/// Numbered content with a gutter from `line_start`; a `truncated` marker when the engine cut it.
fn content_lines(theme: &Theme, row: &Row) -> Vec<Line<'static>> {
    let start = row.snippet.line_start as usize;
    let body: Vec<&str> = row.snippet.content.lines().collect();
    let digits = (start + body.len().max(1)).to_string().len().max(2);
    let mut out: Vec<Line> = body
        .iter()
        .enumerate()
        .map(|(i, text)| {
            Line::from(vec![
                Span::styled(format!("{:>digits$}  ", start + i), widgets::dim(theme)),
                Span::styled(format::safe(text), widgets::text(theme)),
            ])
        })
        .collect();
    if out.is_empty() {
        out.push(Line::styled("empty", widgets::muted(theme)));
    }
    if row.snippet.is_truncated {
        out.push(Line::from(vec![
            Span::styled(" ".repeat(digits + 2), widgets::dim(theme)),
            Span::styled("… truncated", Style::default().fg(theme.orange)),
        ]));
    }
    out
}

type Segment = Vec<Span<'static>>;

fn seg(text: impl Into<String>, style: Style) -> Segment {
    vec![Span::styled(text.into(), style)]
}

fn seg_width(segment: &Segment) -> usize {
    segment.iter().map(|s| s.content.chars().count()).sum()
}

/// Greedy-pack segments into lines of at most `width` cells, joined by `sep`.
fn pack(
    segments: Vec<Segment>,
    sep: &str,
    sep_style: Style,
    width: usize,
) -> Vec<Vec<Span<'static>>> {
    let mut lines: Vec<Vec<Span<'static>>> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for segment in segments {
        let w = seg_width(&segment);
        let sep_w = sep.chars().count();
        if used > 0 && used + sep_w + w > width {
            lines.push(std::mem::take(&mut current));
            used = 0;
        }
        if used > 0 {
            current.push(Span::styled(sep.to_string(), sep_style));
            used += sep_w;
        }
        current.extend(segment);
        used += w;
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Word-wrap `text` to `width` cells (words longer than the width are cut).
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(4);
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in format::safe(text).split_whitespace() {
        let mut word = word.to_string();
        while word.chars().count() > width {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            lines.push(word.chars().take(width).collect());
            word = word.chars().skip(width).collect();
        }
        let need = if current.is_empty() { 0 } else { 1 } + word.chars().count();
        if !current.is_empty() && current.chars().count() + need > width {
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

/// A labelled block: the label on the first line, continuation lines indented under it.
fn block(theme: &Theme, label: &str, body: Vec<Vec<Span<'static>>>) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for (i, mut spans) in body.into_iter().enumerate() {
        let lead = if i == 0 {
            format!("{label:<LABEL$}")
        } else {
            " ".repeat(LABEL)
        };
        spans.insert(0, Span::styled(lead, widgets::dim(theme)));
        out.push(Line::from(spans));
    }
    out
}

fn digest(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= 9 {
        return value.to_string();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

fn meta_lines(app: &App, theme: &Theme, row: &Row, width: usize) -> Vec<Line<'static>> {
    let width = width.saturating_sub(LABEL).max(8);
    let mut out = Vec::new();
    out.extend(reference_block(app, theme, row, width));
    out.extend(provenance_block(theme, row, width));
    out.extend(receipt_block(app, theme, width));
    out.extend(warnings_block(app, theme, width));
    out
}

fn reference_block(app: &App, theme: &Theme, row: &Row, width: usize) -> Vec<Line<'static>> {
    let Some(r) = &row.source_reference else {
        return block(
            theme,
            "reference",
            vec![seg("unknown lineage", Style::default().fg(theme.orange))],
        );
    };
    let (dim, text) = (widgets::dim(theme), widgets::text(theme));
    let pair = |k: &str, v: String, color: Option<Color>| -> Segment {
        vec![
            Span::styled(format!("{k} "), dim),
            Span::styled(v, color.map_or(text, |c| Style::default().fg(c))),
        ]
    };
    let admitted = format::rel_str(&format::safe(&r.admitted_path), &app.root);
    let original = r
        .original_path
        .as_deref()
        .map_or("—".to_string(), format::safe);
    let mut segments = vec![
        pair("kind", source_kind(r.source_kind).into(), None),
        pair(
            "standing",
            standing(r.standing).into(),
            (r.standing == SourceStanding::Unknown).then_some(theme.orange),
        ),
        pair(
            "authority",
            authority(r.authority).into(),
            (r.authority == AuthorityStanding::Unknown).then_some(theme.orange),
        ),
        pair(
            "admitted",
            format::truncate_middle(&admitted, width.saturating_sub(10).max(8)),
            None,
        ),
        pair("blake3", digest(&r.admitted_blake3), None),
        pair(
            "original",
            format::truncate_middle(&original, width.saturating_sub(10).max(8)),
            None,
        ),
    ];
    if let Some(locator) = locator(&r.locator) {
        segments.push(pair("locator", locator, None));
    }
    block(theme, "reference", pack(segments, " · ", dim, width))
}

fn source_kind(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Project => "project",
        SourceKind::Document => "document",
        SourceKind::NativeChat => "native chat",
        SourceKind::Voxtype => "voxtype",
    }
}

fn standing(value: SourceStanding) -> &'static str {
    match value {
        SourceStanding::Original => "original",
        SourceStanding::Derived => "derived",
        SourceStanding::Unknown => "unknown",
    }
}

fn authority(value: AuthorityStanding) -> &'static str {
    match value {
        AuthorityStanding::Unknown => "unknown",
        AuthorityStanding::Operator => "operator",
        AuthorityStanding::Governance => "governance",
        AuthorityStanding::Agent => "agent",
        AuthorityStanding::Research => "research",
        AuthorityStanding::Observation => "observation",
    }
}

/// Locator facts that exist, e.g. `lines 46-52 · session 3f9a2c1d · ms 1200-4800`; `None` when empty.
fn locator(l: &SourceLocator) -> Option<String> {
    let mut parts = Vec::new();
    match (l.line_start, l.line_end) {
        (Some(a), Some(b)) if a != b => parts.push(format!("lines {a}-{b}")),
        (Some(a), _) => parts.push(format!("line {a}")),
        _ => {}
    }
    if let Some(s) = &l.session_id {
        parts.push(format!("session {}", format::short_id(&format::safe(s))));
    }
    if let Some(t) = &l.turn_id {
        parts.push(format!("turn {}", format::short_id(&format::safe(t))));
    }
    if let Some(s) = l.segment_id {
        parts.push(format!("segment {s}"));
    }
    if let (Some(a), Some(b)) = (l.start_ms, l.end_ms) {
        parts.push(format!("ms {a}-{b}"));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn provenance_block(theme: &Theme, row: &Row, width: usize) -> Vec<Line<'static>> {
    let p = &row.provenance;
    let mut segments: Vec<Segment> = Vec::new();
    for (name, score) in p.planes.iter().zip(p.scores.iter()) {
        let mut spans = vec![Span::styled(
            format!("{} ", format::safe(name)),
            widgets::dim(theme),
        )];
        spans.extend(widgets::bar_spans(theme, *score));
        spans.push(Span::styled(
            format!(" {}", format::score(*score)),
            widgets::text(theme),
        ));
        segments.push(spans);
    }
    let mut body = pack(segments, "   ", widgets::dim(theme), width);
    if !p.reason.trim().is_empty() {
        for (i, line) in wrap(&p.reason, width.saturating_sub(8))
            .into_iter()
            .enumerate()
        {
            let lead = if i == 0 { "reason  " } else { "        " };
            body.push(vec![
                Span::styled(lead, widgets::dim(theme)),
                Span::styled(line, widgets::text(theme)),
            ]);
        }
    }
    if body.is_empty() {
        body.push(seg("—", widgets::muted(theme)));
    }
    block(theme, "provenance", body)
}

fn model_chip(theme: &Theme, state: ModelState) -> (char, &'static str, Color) {
    match state {
        ModelState::Ready => ('●', "ready", theme.green),
        ModelState::Bootstrap => ('◐', "bootstrap", theme.orange),
        ModelState::Unverified => ('◐', "unverified", theme.orange),
        ModelState::Blocked => ('✕', "blocked", theme.red),
    }
}

fn rerank_segment(theme: &Theme, receipt: &ContextReceipt) -> Segment {
    let dim = widgets::dim(theme);
    let Some(r) = &receipt.rerank else {
        return vec![
            Span::styled("rerank ", dim),
            Span::styled("—", widgets::muted(theme)),
        ];
    };
    let (word, color) = match r.state {
        RerankState::Off => ("off".to_string(), theme.muted),
        RerankState::Unverified => ("◐ unverified".to_string(), theme.orange),
        RerankState::Active => (format!("● active · depth {}", r.depth), theme.green),
        RerankState::Degraded => ("◐ rerank degraded".to_string(), theme.orange),
        RerankState::Blocked => ("✕ rerank blocked".to_string(), theme.red),
    };
    vec![
        Span::styled("rerank ", dim),
        Span::styled(word, Style::default().fg(color)),
    ]
}

fn receipt_block(app: &App, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let Some(pack_receipt) = app
        .query
        .pack
        .as_ref()
        .and_then(|p| p.receipt.as_ref().map(|r| (p, r)))
    else {
        return block(theme, "receipt", vec![seg("—", widgets::muted(theme))]);
    };
    let (pack, r) = pack_receipt;
    let (dim, text) = (widgets::dim(theme), widgets::text(theme));
    let (glyph, word, color) = model_chip(theme, r.model_status.state);
    let model_id = if r.model_status.identity.is_empty() {
        r.model_identity.as_str()
    } else {
        r.model_status.identity.as_str()
    };
    let plain = |k: &str, v: String| -> Segment {
        vec![Span::styled(format!("{k} "), dim), Span::styled(v, text)]
    };
    let segments = vec![
        plain("generation", format::short_id(&r.generation_id)),
        vec![
            Span::styled("model ", dim),
            Span::styled(
                format::truncate_end(&format::safe(model_id), width.saturating_sub(24).max(12)),
                text,
            ),
            Span::styled(format!(" {glyph} {word}"), Style::default().fg(color)),
            Span::styled(format!(" · {} d", r.model_status.dimensions), dim),
        ],
        rerank_segment(theme, r),
        plain("query", digest(&r.query_blake3)),
        plain("config", digest(&r.config_blake3)),
        plain(
            "tokens",
            format!(
                "{} / {}",
                format::count(pack.total_tokens_used as u64),
                format::count(pack.token_budget as u64)
            ),
        ),
        plain(
            "candidates",
            format!(
                "{} → {}",
                pack.candidates_considered, pack.candidates_included
            ),
        ),
    ];
    block(theme, "receipt", pack_lines(segments, dim, width))
}

fn pack_lines(segments: Vec<Segment>, dim: Style, width: usize) -> Vec<Vec<Span<'static>>> {
    pack(segments, " · ", dim, width)
}

fn warnings_block(app: &App, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let warnings: &[String] = app
        .query
        .pack
        .as_ref()
        .and_then(|p| p.receipt.as_ref())
        .map_or(&[], |r| r.warnings.as_slice());
    let label = format!("warnings {}", warnings.len());
    if warnings.is_empty() {
        return block(theme, &label, vec![seg("none", widgets::muted(theme))]);
    }
    let digits = warnings.len().to_string().len();
    let mut body: Vec<Vec<Span<'static>>> = Vec::new();
    for (n, warning) in warnings.iter().enumerate() {
        let lead = digits + 1;
        for (i, line) in wrap(warning, width.saturating_sub(lead).max(8))
            .into_iter()
            .enumerate()
        {
            let number = if i == 0 {
                format!("{:>digits$} ", n + 1)
            } else {
                " ".repeat(lead)
            };
            body.push(vec![
                Span::styled(
                    number,
                    Style::default()
                        .fg(theme.orange)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(line, widgets::text(theme)),
            ]);
        }
    }
    block(theme, &label, body)
}

#[cfg(test)]
mod tests {
    use super::super::results::fixture;
    use super::*;

    fn plain(lines: &[Line]) -> String {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn clean(text: &str) {
        assert!(!text.contains("null"), "{text}");
        assert!(!text.contains("{\""), "{text}");
    }

    #[test]
    fn source_120_stacks_content_then_reference_provenance_receipt_warnings() {
        let mut app = fixture::app();
        app.focus = Pane::Source;
        let text = fixture::render(&app, 120, 40);
        assert!(
            text.contains("⁵source") && text.contains("src/transport.rs:46-52"),
            "{text}"
        );
        assert!(text.contains("AUTHORITY · 0.91"), "{text}");
        assert!(text.contains("46  pub fn bind"), "{text}");
        let order = ["reference", "provenance", "receipt", "warnings 2"]
            .map(|k| text.find(k).unwrap_or(usize::MAX));
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}\n{text}");
        assert!(text.contains("semantic ▰▰▰▰▱ 0.78"), "{text}");
        assert!(text.contains("◐ unverified"), "{text}");
        assert!(
            text.contains("tokens 1\u{2009}412 / 4\u{2009}000") && text.contains("48 → 7"),
            "{text}"
        );
        clean(&text);
    }

    #[test]
    fn source_220_is_side_by_side() {
        let app = fixture::app();
        let text = fixture::render(&app, 220, 55);
        let line = text
            .lines()
            .find(|l| l.contains("46  pub fn bind"))
            .unwrap();
        assert!(
            line.contains("reference"),
            "content and reference share a row: {line}"
        );
        assert!(text.contains("warnings 2"), "{text}");
        clean(&text);
    }

    #[test]
    fn null_source_reference_reads_unknown_lineage() {
        let mut app = fixture::app();
        app.query.selected = 2;
        let text = fixture::render(&app, 120, 40);
        assert!(text.contains("unknown lineage"), "{text}");
        clean(&text);
        app.query.selected = 0;
        assert!(!fixture::render(&app, 120, 40).contains("unknown lineage"));
    }

    #[test]
    fn truncated_snippets_carry_the_marker() {
        let mut app = fixture::app();
        app.query.selected = 3;
        let text = fixture::render(&app, 120, 40);
        assert!(text.contains("… truncated"), "{text}");
        app.query.selected = 0;
        assert!(!fixture::render(&app, 120, 40).contains("truncated"));
    }

    #[test]
    fn warnings_get_numbered_wrapped_lines() {
        let app = fixture::app();
        let theme = super::super::super::theme::fallback();
        let lines = warnings_block(&app, &theme, 40);
        let text = plain(&lines);
        assert!(text.starts_with("warnings 2  1 token counts"), "{text}");
        assert!(text.lines().count() > 2, "long warnings wrap: {text}");
        assert!(
            text.lines()
                .any(|l| l.starts_with("            2 one or more")),
            "{text}"
        );
        assert!(text.lines().all(|l| l.chars().count() <= 52), "{text}");
    }

    #[test]
    fn scroll_moves_the_window_and_clamps_at_the_end() {
        let mut app = fixture::app();
        app.query.rows[0].snippet.content =
            (1..=30).map(|n| format!("line number {n}\n")).collect();
        app.query.rows[0].snippet.line_start = 46;
        let top = fixture::render(&app, 120, 40);
        assert!(top.contains("46  line number 1"), "{top}");
        app.source_scroll = 4;
        let scrolled = fixture::render(&app, 120, 40);
        assert_ne!(top, scrolled);
        assert!(
            !scrolled.contains("46  line number 1") && scrolled.contains("50  line number 5"),
            "{scrolled}"
        );
        app.source_scroll = 10_000;
        let end = fixture::render(&app, 120, 40);
        assert!(end.contains("warnings 2"), "{end}");
    }

    #[test]
    fn end_then_pageup_moves() {
        let mut app = fixture::app();
        app.query.rows[0].snippet.content =
            (1..=80).map(|n| format!("line number {n}\n")).collect();
        app.query.rows[0].snippet.line_start = 1;
        app.focus = Pane::Source;
        fixture::render(&app, 120, 40);
        app.jump(true);
        let end = fixture::render(&app, 120, 40);
        app.scroll(Pane::Source, -10);
        let up = fixture::render(&app, 120, 40);
        assert_ne!(end, up, "first upward press must move the pane");
        assert_eq!(app.source_scroll, app.source_max.get().unwrap() - 10);
    }

    #[test]
    fn no_selection_without_rows() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        assert!(fixture::render(&app, 120, 40).contains("no selection"));
    }

    #[test]
    fn locator_and_digest_formatting() {
        assert_eq!(digest(&format!("1b7e{}c92f", "0".repeat(56))), "1b7e…c92f");
        let l = SourceLocator {
            session_id: Some("abcdef0123456789".into()),
            start_ms: Some(1),
            end_ms: Some(9),
            ..Default::default()
        };
        assert_eq!(locator(&l).unwrap(), "session abcdef01 ms 1-9");
        assert!(locator(&SourceLocator::default()).is_none());
    }
}
