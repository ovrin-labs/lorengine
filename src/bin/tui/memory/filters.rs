//! Explicit overrides, kept apart from the shared core's interpretation of free words.
use lorengine::{
    query_stores::{ask::AskRequest, text},
    Error, Result,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    pub project: String,
    pub from: String,
    pub to: String,
    pub kind: String,
}

fn nonempty(value: &str) -> Option<String> {
    (!value.trim().is_empty()).then(|| value.trim().to_owned())
}

impl Filters {
    pub fn validate(&self) -> Result<()> {
        for date in [&self.from, &self.to] {
            if !date.trim().is_empty() && text::parse_iso(date.trim()).is_none() {
                return Err(Error::InvalidInput("Dates must be YYYY-MM-DD".into()));
            }
        }
        if let (Some(from), Some(to)) = (
            text::parse_iso(self.from.trim()),
            text::parse_iso(self.to.trim()),
        ) {
            if from > to {
                return Err(Error::InvalidInput(
                    "First date must not follow last date".into(),
                ));
            }
        }
        // The kinds documented by ask --help; no interpretation of question words lives here.
        const KINDS: &[&str] = &[
            "campaign",
            "result",
            "rows",
            "fault",
            "deferred",
            "task",
            "outcome",
            "passage",
            "ledger",
            "decision",
            "memory",
            "agents",
            "skill",
            "document",
            "code",
            "reference",
            "typed",
        ];
        if !self.kind.trim().is_empty()
            && self
                .kind
                .split(',')
                .any(|kind| !KINDS.contains(&kind.trim()))
        {
            return Err(Error::InvalidInput(
                "Unsupported kind; see help for allowed kinds".into(),
            ));
        }
        Ok(())
    }

    pub fn apply(&self, request: &mut AskRequest) {
        request.project = nonempty(&self.project);
        request.from = nonempty(&self.from);
        request.to = nonempty(&self.to);
        request.kind = nonempty(&self.kind);
    }
}

/// Draft edits stay separate from the effective overrides until all four fields validate.
pub struct Draft {
    pub fields: [super::super::app::Input; 4],
    pub active: usize,
    pub error: Option<String>,
}
pub enum Edit {
    Stay,
    Apply(Filters),
    Cancel,
}
impl Draft {
    pub fn new(filters: &Filters) -> Self {
        fn input(text: &str) -> super::super::app::Input {
            let mut input = super::super::app::Input::default();
            for c in text.chars() {
                input.insert(c);
            }
            input
        }
        Self {
            fields: [
                input(&filters.project),
                input(&filters.from),
                input(&filters.to),
                input(&filters.kind),
            ],
            active: 0,
            error: None,
        }
    }
    pub fn values(&self) -> Filters {
        Filters {
            project: self.fields[0].text.trim().into(),
            from: self.fields[1].text.trim().into(),
            to: self.fields[2].text.trim().into(),
            kind: self.fields[3].text.trim().into(),
        }
    }
    pub fn dispatch(&mut self, key: crossterm::event::KeyEvent) -> Edit {
        use super::super::{
            app::{Command, Input, Mode},
            keymap,
        };
        use crossterm::event::KeyCode;
        match key.code {
            KeyCode::Tab => {
                self.active = (self.active + 1) % 4;
                return Edit::Stay;
            }
            KeyCode::BackTab => {
                self.active = (self.active + 3) % 4;
                return Edit::Stay;
            }
            KeyCode::Enter => {
                let values = self.values();
                match values.validate() {
                    Ok(()) => return Edit::Apply(values),
                    Err(Error::InvalidInput(reason)) => self.error = Some(reason),
                    Err(_) => self.error = Some("Cannot apply filters".into()),
                }
                return Edit::Stay;
            }
            _ => {}
        }
        let input = &mut self.fields[self.active];
        let before = input.text.clone();
        match keymap::resolve(&Mode::Search(Input::default()), key) {
            Command::InputCancel => return Edit::Cancel,
            Command::InputChar(c) => input.insert(c),
            Command::InputBackspace => input.backspace(),
            Command::InputDelete => input.delete(),
            Command::InputLeft => input.left(),
            Command::InputRight => input.right(),
            Command::InputHome => input.home(),
            Command::InputEnd => input.end(),
            Command::InputClear => input.clear(),
            _ => {}
        }
        if input.text != before {
            self.error = None;
        }
        Edit::Stay
    }
}

pub fn draw(f: &mut ratatui::Frame, draft: &Draft, theme: &super::super::theme::Theme) {
    use super::super::ui::{self, widgets};
    use ratatui::{
        layout::Rect,
        style::Style,
        text::{Line, Span},
        widgets::{Clear, Paragraph},
    };
    let area = f.area();
    let width = if ui::is_wide(area) { 110 } else { 76 };
    let rect = Rect::new(area.x + (area.width - width) / 2, area.y + 3, width, 14);
    f.render_widget(Clear, rect);
    let block = widgets::named_pane_block(
        theme,
        "Filters",
        true,
        Vec::new(),
        None,
        vec![("Tab", "field"), ("Enter", "apply"), ("Esc", "cancel")],
    );
    let inner = block.inner(rect);
    f.render_widget(
        Paragraph::new("")
            .style(Style::default().bg(theme.bar_bg))
            .block(block),
        rect,
    );
    for (i, label) in ["Project", "First date", "Last date", "Kind"]
        .into_iter()
        .enumerate()
    {
        let prompt = format!(" {label:<10} [");
        let (mut line, cursor) = widgets::input_line(theme, &prompt, &draft.fields[i], 39);
        let padding = 39usize.saturating_sub(line.width());
        line.spans.push(Span::raw(" ".repeat(padding)));
        line.spans.push(Span::styled(
            "]",
            if draft.active == i {
                Style::default().fg(theme.accent)
            } else {
                widgets::dim(theme)
            },
        ));
        f.render_widget(
            Paragraph::new(line),
            Rect {
                y: inner.y + i as u16,
                height: 1,
                ..inner
            },
        );
        if draft.active == i {
            f.set_cursor_position((inner.x + cursor.min(38), inner.y + i as u16));
        }
    }
    for (offset, text) in [
        (5, " Blank fields allow question parsing."),
        (6, " Dates must be YYYY-MM-DD."),
    ] {
        f.render_widget(
            Paragraph::new(text).style(widgets::dim(theme)),
            Rect {
                y: inner.y + offset,
                height: 1,
                ..inner
            },
        );
    }
    if let Some(error) = &draft.error {
        f.render_widget(
            Paragraph::new(Line::styled(
                format!(" {error}"),
                Style::default().fg(theme.red),
            )),
            Rect {
                y: inner.y + 8,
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
    fn l04_filters_reject_impossible_dates_and_reversed_bounds() {
        let mut filters = Filters {
            from: "2026-02-30".into(),
            ..Default::default()
        };
        assert!(filters.validate().is_err());
        filters.from = "2026-10-25".into();
        filters.to = "2026-10-01".into();
        assert!(filters.validate().is_err());
        filters.to.clear();
        filters.kind = "campaign,agents".into();
        assert!(filters.validate().is_ok());
        filters.kind = "invented".into();
        assert!(filters.validate().is_err());
    }
    #[test]
    fn l04_clearing_overrides_preserves_question_and_clock() {
        let mut request = AskRequest {
            question: "last week about Lorengine".into(),
            project: Some("qroc".into()),
            today: text::parse_iso("2026-10-25"),
            ..Default::default()
        };
        Filters::default().apply(&mut request);
        assert_eq!(request.question, "last week about Lorengine");
        assert_eq!(request.project, None);
        assert_eq!(request.today, text::parse_iso("2026-10-25"));
    }
}
