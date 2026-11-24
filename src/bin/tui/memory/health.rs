//! Exact permitted-store metadata in the accepted full-canvas detail view.
use super::super::{theme::Theme, ui::widgets};
use super::{answers::wrap, view::View};
use ratatui::{
    layout::Rect,
    text::Line,
    widgets::{Clear, Paragraph},
    Frame,
};

pub fn human_size(bytes: u64) -> String {
    if bytes >= 1024 {
        format!("{} KiB", bytes / 1024)
    } else {
        format!("{bytes} B")
    }
}

pub fn draw(f: &mut Frame, area: Rect, view: &View, theme: &Theme) {
    f.render_widget(Clear, area);
    let block = widgets::named_pane_block(
        theme,
        "Store health",
        true,
        Vec::new(),
        None,
        vec![("r", "read metadata"), ("Esc", "return")],
    );
    let inner = block.inner(area);
    f.render_widget(block, area);
    let mut rows: Vec<Line<'static>> = Vec::new();
    for store in &view.stores {
        let count = |value: i64| {
            if store.built {
                value.to_string()
            } else {
                "unknown".into()
            }
        };
        let size = if store.built {
            format!("{} bytes ({})", store.bytes, human_size(store.bytes))
        } else {
            "unknown".into()
        };
        let duration = store
            .update_ms
            .as_ref()
            .map_or("unknown".into(), |s| format!("{s} ms"));
        let fields = [
            format!(
                "{} · {}",
                store.store.name(),
                if store.built { "ready" } else { "not built" }
            ),
            format!(
                "Sources {} · Passages {}",
                count(store.units),
                count(store.passages)
            ),
            format!("Size {size}"),
            format!(
                "Updated {}",
                store.updated_at.as_deref().unwrap_or("unknown")
            ),
            format!("Update time {duration}"),
            "Freshness unknown".into(),
        ];
        for field in fields {
            rows.extend(wrap(&field, inner.width, widgets::text(theme)));
        }
        rows.push(Line::raw(""));
    }
    if rows.is_empty() {
        rows.push(Line::raw("Store unavailable"));
    }
    let maximum = rows.len().saturating_sub(inner.height as usize);
    let scroll = view.health_scroll.get().min(maximum);
    view.health_scroll.set(scroll);
    view.health_max.set(maximum);
    f.render_widget(
        Paragraph::new(
            rows.into_iter()
                .skip(scroll)
                .take(inner.height as usize)
                .collect::<Vec<_>>(),
        ),
        inner,
    );
}
