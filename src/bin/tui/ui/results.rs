//! The ⁴results pane: title tabs, refinement chips, hit table, empty states.
use super::super::app::{App, Chip, DaemonState, Pane, Row};
use super::super::format;
use super::super::theme::Theme;
use super::{query, widgets};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

/// Path column width: 32 cells below 160 columns, 52 from 160.
pub const PATH_NARROW: usize = 32;
pub const PATH_WIDE: usize = 52;
/// `▶ ` marker, `AUTH`, two gaps, `0.91`, two gaps.
const LEAD: usize = 2 + 4 + 2 + 4 + 2;
const LINES_WIDTH: usize = 9;

pub fn draw(f: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let wide = super::is_wide(f.area());
    let focused = app.focus == Pane::Results;
    let q = &app.query;
    let has_query = !q.text.trim().is_empty();

    let right = right_tab(app, theme);
    // `┐ … ┌─` plus the closing corner
    let right_width: usize = right
        .iter()
        .map(|s| s.content.chars().count())
        .sum::<usize>()
        + 6;
    let chips_width = if wide {
        query::chips_text(q, true).chars().count() + 5
    } else {
        0
    };
    // corner + `─┐▸⁴results ┌` (14) + the query tab's `─┐ ` and ` ┌` (6), no air
    let room = (area.width as usize)
        .saturating_sub(14 + 6 + right_width + chips_width)
        .max(8);

    let mut tabs: Vec<Vec<Span>> = Vec::new();
    if has_query {
        let text = query::quoted(&q.text, room);
        tabs.push(vec![Span::styled(
            format!(" {text} "),
            widgets::title_style(theme, true),
        )]);
        if wide {
            let mut chips = vec![Span::raw(" ")];
            chips.extend(query::chip_spans(theme, q, true));
            chips.push(Span::raw(" "));
            tabs.push(chips);
        }
    }
    let right_tab = has_query.then_some(right);
    let block = widgets::pane_block(theme, Pane::Results, focused, tabs, right_tab);
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    if q.rows.is_empty() {
        let (phrase, color) = empty_phrase(app, theme);
        f.render_widget(
            Paragraph::new(Line::styled(phrase, Style::default().fg(color))),
            inner,
        );
        return;
    }

    let mut lines: Vec<Line> = Vec::new();
    if !wide {
        lines.push(Line::from(query::chip_spans(theme, q, false)));
    }
    let path_width = if wide { PATH_WIDE } else { PATH_NARROW };
    lines.push(header(theme, path_width));
    let used = lines.len();
    let viewport = (inner.height as usize).saturating_sub(used).max(1);
    let selected = q.selected.min(q.rows.len() - 1);
    let offset = if selected >= viewport {
        selected + 1 - viewport
    } else {
        0
    };
    for (i, row) in q.rows.iter().enumerate().skip(offset).take(viewport) {
        lines.push(row_line(
            app,
            theme,
            row,
            i == selected,
            path_width,
            inner.width as usize,
        ));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

/// `[DEGRADED ·] N hits · used/budget tok`.
fn right_tab(app: &App, theme: &Theme) -> Vec<Span<'static>> {
    let q = &app.query;
    let mut spans = Vec::new();
    if let Some(badge) = query::degraded_badge(theme, q) {
        spans.push(badge);
        spans.push(Span::styled(" · ", widgets::muted(theme)));
    }
    let noun = if q.rows.len() == 1 { "hit" } else { "hits" };
    let mut text = format!("{} {noun}", q.rows.len());
    if let Some(pack) = &q.pack {
        text.push_str(&format!(
            " · {}/{} tok",
            format::count(pack.total_tokens_used as u64),
            format::count(pack.token_budget as u64)
        ));
    }
    spans.push(Span::styled(text, widgets::text(theme)));
    spans
}

fn header(theme: &Theme, path_width: usize) -> Line<'static> {
    let style = widgets::dim(theme);
    Line::styled(
        format!(
            "  {:<4}  {:<5} {:<pw$} {:<lw$} {}",
            "kind",
            "score",
            "path",
            "lines",
            "preview",
            pw = path_width,
            lw = LINES_WIDTH
        ),
        style,
    )
}

fn row_line(
    app: &App,
    theme: &Theme,
    row: &Row,
    selected: bool,
    path_width: usize,
    width: usize,
) -> Line<'static> {
    let path = truncate_path(
        &format::rel_str(&format::safe(&row.file_path), &app.root),
        path_width,
    );
    let range = format::lines(row.snippet.line_start, row.snippet.line_end);
    let room = width
        .saturating_sub(LEAD + path_width + 1 + LINES_WIDTH + 1)
        .max(1);
    let preview = format::truncate_end(&first_line(&row.snippet.content), room);
    let path_color = if row.is_conversation {
        theme.magenta
    } else {
        theme.fg
    };
    let kind_style = Style::default()
        .fg(widgets::kind_color(theme, row.kind))
        .add_modifier(Modifier::BOLD);
    let mut spans = vec![
        Span::styled(
            if selected { "▶ " } else { "  " },
            Style::default().fg(theme.accent),
        ),
        Span::styled(format!("{:<4}", row.kind.badge()), kind_style),
        Span::raw("  "),
        Span::styled(
            format!("{:>4}", format::score(row.score)),
            widgets::text(theme),
        ),
        Span::raw("  "),
        Span::styled(
            format!("{path:<path_width$}"),
            Style::default().fg(path_color),
        ),
        Span::raw(" "),
        Span::styled(format!("{range:<LINES_WIDTH$}"), widgets::dim(theme)),
        Span::raw(" "),
        Span::styled(preview, widgets::dim(theme)),
    ];
    let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    if used < width {
        spans.push(Span::raw(" ".repeat(width - used)));
    }
    let line = Line::from(spans);
    if selected {
        line.patch_style(Style::default().bg(theme.selection))
    } else {
        line
    }
}

/// First non-empty line of a snippet, trimmed and free of control characters.
pub fn first_line(content: &str) -> String {
    content
        .lines()
        .map(|l| format::safe(l).trim().to_string())
        .find(|l| !l.is_empty())
        .unwrap_or_default()
}

/// Middle-truncate a path to `width` cells, dropping directory text before the file name.
pub fn truncate_path(path: &str, width: usize) -> String {
    let count = path.chars().count();
    if count <= width {
        return path.to_string();
    }
    if let Some((dir, name)) = path.rsplit_once('/') {
        let name_len = name.chars().count();
        // `head…/name` needs at least one head character plus the ellipsis and slash.
        if name_len + 3 <= width {
            let head: String = dir.chars().take(width - name_len - 2).collect();
            return format!("{head}…/{name}");
        }
    }
    format::truncate_middle(path, width)
}

/// Phrase and colour for a pane with no rows: the query state, or what blocks querying.
fn empty_phrase(app: &App, theme: &Theme) -> (String, Color) {
    let obs = &app.observation;
    let has_query = !app.query.text.trim().is_empty();
    let locked = obs.lock.locked || obs.daemon == DaemonState::IntentionallyOff;
    if locked {
        return (
            format!("locked off · {}", format::safe(&obs.lock.reason)),
            theme.red,
        );
    }
    if !has_query {
        return match obs.daemon {
            DaemonState::Absent => ("no query · daemon absent".to_string(), theme.muted),
            _ => ("no query".to_string(), theme.muted),
        };
    }
    let message = &app.message;
    let text = message.text.as_str();
    if matches!(message.chip, Chip::Err | Chip::Off) {
        if text.starts_with("daemon absent") {
            return ("daemon absent".into(), theme.muted);
        }
        if text.starts_with("locked off") {
            let reason = text.split_once('·').map_or("", |(_, r)| r.trim());
            return (format!("locked off · {}", format::safe(reason)), theme.red);
        }
        if text.starts_with("not queryable") {
            return ("not queryable · no admitted generation".into(), theme.red);
        }
        if text.starts_with("stale socket") {
            return ("socket present · nobody answering".into(), theme.orange);
        }
        if text.starts_with("busy") {
            return ("another mutation active".into(), theme.orange);
        }
        if text.starts_with("embedding failed") {
            return ("embedding failed".into(), theme.red);
        }
    }
    ("no hits".to_string(), theme.muted)
}

#[cfg(test)]
pub(super) mod fixture {
    //! Seven-row `App` fixture shared by the results and source snapshot tests.
    use super::super::super::app::{App, Row, RowKind};
    use lorengine::types::{
        AuthorityStanding, ContextPack, ContextReceipt, ContextSnippet, ModelState, ModelStatus,
        Provenance, QueryIntent, QueryOptions, QueryPlan, RerankState, RerankStatus, SourceKind,
        SourceLocator, SourceReference, SourceStanding,
    };

    pub fn reference(path: &str) -> SourceReference {
        SourceReference {
            schema_version: 1,
            source_id: "src-1".into(),
            source_kind: SourceKind::Project,
            admitted_path: path.into(),
            admitted_blake3: "1b7e".to_string() + &"0".repeat(56) + "c92f",
            original_path: None,
            original_blake3: None,
            locator: SourceLocator {
                line_start: Some(46),
                line_end: Some(52),
                ..SourceLocator::default()
            },
            standing: SourceStanding::Original,
            authority: AuthorityStanding::Governance,
            supersedes: vec![],
            annotations: Default::default(),
        }
    }

    fn row(kind: RowKind, path: &str, score: f32, a: u32, b: u32, body: &str) -> Row {
        Row {
            kind,
            chunk_id: format!("chunk-{path}-{a}"),
            file_path: path.into(),
            snippet: ContextSnippet {
                content: body.into(),
                line_start: a,
                line_end: b,
                is_truncated: false,
            },
            score,
            provenance: Provenance {
                planes: vec!["semantic".into(), "lexical".into(), "authority".into()],
                scores: vec![0.78, 0.55, 1.0],
                reason: "authority guarantee · architecture".into(),
            },
            source_reference: Some(reference(path)),
            relation: None,
            is_conversation: false,
            session_id: None,
        }
    }

    pub fn model_status() -> ModelStatus {
        ModelStatus {
            schema_version: 1,
            backend: "command".into(),
            identity: "qwen3-embedding-0.6b-q8_0".into(),
            dimensions: 1024,
            state: ModelState::Unverified,
            model_path: None,
            model_blake3: None,
            tool_path: None,
            tool_blake3: None,
            tokenizer_identity: None,
            preprocessing_identity: None,
            reasons: vec![],
        }
    }

    pub fn app() -> App {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        let body = "pub fn bind(path: &Path) -> io::Result<UnixListener> {\n    with_socket_path(path, |short| UnixListener::bind(short))\n}\n";
        let mut rows = vec![
            row(RowKind::Authority, "src/transport.rs", 0.91, 46, 52, body),
            row(
                RowKind::Authority,
                "docs/operator/terminal.md",
                0.88,
                8,
                11,
                "Opening reads local lock state",
            ),
            row(
                RowKind::Anchor,
                "src/daemon.rs",
                0.74,
                70,
                84,
                "let listener = transport::bind(&socket)?;",
            ),
            row(
                RowKind::Anchor,
                "src/some/very/deeply/nested/module/directory/tree/config_resolution_helpers.rs",
                0.63,
                424,
                432,
                "pub fn socket_path(&self) -> PathBuf {",
            ),
            row(
                RowKind::Evidence,
                "src/client.rs",
                0.41,
                33,
                56,
                "let endpoint = config.socket_path(root);",
            ),
            row(
                RowKind::Evidence,
                "README.md",
                0.37,
                40,
                47,
                "The daemon listens on a project-relative Unix socket",
            ),
            row(
                RowKind::Neighbor,
                "src/protocol.rs",
                0.22,
                134,
                141,
                "pub fn call<T: Serialize>(",
            ),
        ];
        rows[1].is_conversation = true;
        rows[1].session_id = Some("session-1".into());
        rows[2].source_reference = None;
        rows[3].snippet.is_truncated = true;
        let receipt = ContextReceipt {
            schema_version: 1,
            generation_id: "9f3c21ab7e0d4c5a8b2f1e6d3a9c0b47".into(),
            source_digest: "d".repeat(64),
            model_identity: "qwen3-embedding-0.6b-q8_0".into(),
            embedding_dimensions: 1024,
            config_blake3: "77c0".to_string() + &"0".repeat(56) + "1a2e",
            query_blake3: "5e1a".to_string() + &"0".repeat(56) + "90bd",
            query_options: QueryOptions::default(),
            plan: QueryPlan {
                intent: QueryIntent::Exploratory,
                semantic_budget: 0,
                lexical_budget: 0,
                structural_budget: 0,
                require_structural_traversal: false,
                require_authority_anchors: false,
                search_staging_first: false,
                lexical_field: None,
                authority_guarantee_paths: vec![],
                context_aggressiveness: 0.0,
                classification_rule: String::new(),
            },
            model_status: model_status(),
            rerank: Some(RerankStatus {
                state: RerankState::Off,
                model_id: String::new(),
                depth: 0,
                model_path: None,
                model_blake3: None,
                tool_blake3: None,
                scored: 0,
                reasons: vec![],
            }),
            warnings: vec![
                "token counts are character/4 estimates, not verified model-tokenizer counts"
                    .into(),
                "one or more source references have unverified originals or unknown authority"
                    .into(),
            ],
        };
        app.query.text = "where is the daemon socket bound".into();
        app.query.pack = Some(ContextPack {
            primary_anchors: vec![],
            authority_anchors: vec![],
            supporting_evidence: vec![],
            structural_neighbors: vec![],
            omissions: vec![],
            total_tokens_used: 1412,
            token_budget: 4000,
            candidates_considered: 48,
            candidates_included: 7,
            receipt: Some(receipt),
        });
        app.query.rows = rows;
        app.query.degraded = Some("semantic: bootstrap — hashing; lexical-only results".into());
        app
    }

    pub fn render(app: &App, w: u16, h: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| super::super::draw(f, app, &super::super::super::theme::fallback()))
            .unwrap();
        terminal.backend().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::app::RowKind;
    use super::super::super::theme::fallback;
    use super::fixture;
    use super::*;

    fn shown(w: u16, h: u16) -> String {
        fixture::render(&fixture::app(), w, h)
    }

    fn clean(text: &str) {
        assert!(!text.contains("null"), "{text}");
        assert!(!text.contains("{\""), "{text}");
    }

    #[test]
    fn results_120_has_badges_chips_and_the_degraded_tab() {
        let text = shown(120, 40);
        for want in [
            "⁴results",
            "AUTH",
            "ANCH",
            "EVID",
            "NBR",
            "DEGRADED",
            "7 hits · 1\u{2009}412/4\u{2009}000 tok",
        ] {
            assert!(text.contains(want), "missing {want}\n{text}");
        }
        assert!(
            text.contains("scope all · limit 5 · boost 0 · excluded chunks 0 · paths 0"),
            "{text}"
        );
        assert!(
            text.contains(":46-52") && text.contains(":424-432"),
            "{text}"
        );
        assert!(text.contains("0.91") && text.contains("0.22"), "{text}");
        assert!(
            text.contains("\"where is the"),
            "the quoted query leads the title\n{text}"
        );
        clean(&text);
    }

    #[test]
    fn results_220_puts_the_chips_in_the_title_and_widens_the_path() {
        let text = shown(220, 55);
        let title = text.lines().nth(1).unwrap();
        assert!(
            title.contains("all · limit 5 · boost 0 · excl 0/0"),
            "{title}"
        );
        assert!(
            title.contains("\"where is the daemon socket bound\""),
            "wide titles keep the whole query\n{title}"
        );
        assert!(
            title.contains("DEGRADED") && title.contains("7 hits"),
            "{title}"
        );
        assert!(
            !text.contains("scope all · limit 5"),
            "the sub-header is narrow-only"
        );
        // 52-cell path column: the 78-character path is cut but keeps its file name.
        assert!(text.contains("config_resolution_helpers.rs"), "{text}");
        assert!(text.contains(":424-432"), "{text}");
        clean(&text);
    }

    #[test]
    fn selected_row_carries_the_marker_and_the_selection_fill() {
        let mut app = fixture::app();
        app.query.selected = 2;
        let text = fixture::render(&app, 120, 40);
        let marked: Vec<&str> = text.lines().filter(|l| l.contains('▶')).collect();
        assert_eq!(marked.len(), 1, "{text}");
        assert!(marked[0].contains("src/daemon.rs"), "{}", marked[0]);
    }

    #[test]
    fn selection_stays_visible_when_the_list_is_longer_than_the_pane() {
        let mut app = fixture::app();
        let template = app.query.rows[0].clone();
        for i in 0..30 {
            let mut row = template.clone();
            row.file_path = format!("src/generated/file_{i:02}.rs");
            app.query.rows.push(row);
        }
        app.query.selected = 35;
        let text = fixture::render(&app, 120, 40);
        assert!(text.contains("file_28.rs"), "{text}");
        assert!(
            text.lines()
                .any(|l| l.contains('▶') && l.contains("file_28.rs")),
            "{text}"
        );
        assert!(
            !text.contains("transport.rs")
                || !text
                    .lines()
                    .any(|l| l.contains('▶') && l.contains("transport.rs"))
        );
    }

    #[test]
    fn conversation_rows_use_the_magenta_tint() {
        let app = fixture::app();
        let theme = fallback();
        let row = &app.query.rows[1];
        let line = row_line(&app, &theme, row, false, PATH_NARROW, 78);
        assert!(line
            .spans
            .iter()
            .any(|s| s.style.fg == Some(theme.magenta) && s.content.contains("terminal.md")));
        let plain = row_line(&app, &theme, &app.query.rows[0], false, PATH_NARROW, 78);
        assert!(!plain
            .spans
            .iter()
            .any(|s| s.style.fg == Some(theme.magenta)));
    }

    #[test]
    fn path_truncation_keeps_the_file_name() {
        let long = "src/some/very/deeply/nested/module/directory/tree/config_resolution_helpers.rs";
        for width in [32, 52] {
            let out = truncate_path(long, width);
            assert_eq!(out.chars().count(), width, "{out}");
            assert!(
                out.ends_with("/config_resolution_helpers.rs") || width < 30,
                "{out}"
            );
            assert!(out.contains('…'));
        }
        assert_eq!(truncate_path("src/a.rs", 32), "src/a.rs");
    }

    #[test]
    fn empty_states_use_the_design_phrases() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::open(dir.path(), &lorengine::config::Config::default(), None);
        let text = fixture::render(&app, 120, 40);
        assert!(text.contains("no query · daemon absent"), "{text}");
        assert!(!text.contains("DEGRADED"));

        app.query.text = "anything".into();
        assert!(fixture::render(&app, 120, 40).contains("no hits"));

        app.message =
            super::super::super::app::Message::new(Chip::Err, "not queryable · a preview");
        assert!(fixture::render(&app, 120, 40).contains("not queryable · no admitted generation"));

        app.message = super::super::super::app::Message::new(Chip::Off, "daemon absent · s start");
        assert!(fixture::render(&app, 120, 40).contains("daemon absent"));

        app.observation.lock.locked = true;
        app.observation.lock.reason = "operator lock".into();
        assert!(fixture::render(&app, 120, 40).contains("locked off · operator lock"));
    }

    #[test]
    fn healthy_query_has_no_degraded_badge() {
        let mut app = fixture::app();
        app.query.degraded = None;
        let text = fixture::render(&app, 120, 40);
        assert!(!text.contains("DEGRADED"), "{text}");
        assert!(text.contains("7 hits"));
    }

    #[test]
    fn kind_badges_cover_every_row_kind() {
        assert_eq!(
            [
                RowKind::Authority,
                RowKind::Anchor,
                RowKind::Evidence,
                RowKind::Neighbor
            ]
            .map(RowKind::badge),
            ["AUTH", "ANCH", "EVID", "NBR"]
        );
    }
}
