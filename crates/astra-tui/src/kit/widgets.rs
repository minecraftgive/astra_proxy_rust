use super::{
    layout::RenderedRows,
    text,
    theme::{self, Tone},
    tokens::{self, Role},
};
use ratatui::{
    layout::{Margin, Rect},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, List, ListState, Paragraph, Wrap},
    Frame,
};

pub struct Panel<'a> {
    title: Line<'a>,
    focused: bool,
    tone: Option<Tone>,
    hints: Option<Line<'a>>,
}

impl<'a> Panel<'a> {
    pub fn new(title: impl Into<Line<'a>>) -> Self {
        Self {
            title: title.into(),
            focused: false,
            tone: None,
            hints: None,
        }
    }
    pub fn pane(title: &str, focused: bool) -> Self {
        let g = tokens::glyphs();
        let badge = if focused { g.running } else { g.stopped };
        let label = if title.is_empty() {
            format!(" {badge} ")
        } else {
            format!(" {badge} {title} ")
        };
        Self::new(label).focused(focused)
    }
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = Some(tone);
        self
    }
    pub fn hints(mut self, line: Line<'a>) -> Self {
        self.hints = Some(line);
        self
    }
    pub fn block(self) -> Block<'a> {
        let border_style = match self.tone {
            Some(tone) => tokens::fg(tone.role()),
            None => theme::border(self.focused),
        };
        let border_type = if self.focused || self.tone.is_some() {
            BorderType::Rounded
        } else {
            BorderType::Plain
        };
        let mut block = Block::default()
            .title(self.title)
            .borders(Borders::ALL)
            .border_type(border_type)
            .title_style(theme::panel_title(self.focused))
            .border_style(border_style);
        if let Some(hints) = self.hints {
            block = block.title_bottom(hints);
        }
        block
    }
    pub fn render(self, frame: &mut Frame<'_>, area: Rect) -> Rect {
        let block = self.block();
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    }
}

/// Inline status badge padded with a single space on each side.
pub fn badge(text: &str, tone: Tone) -> Span<'static> {
    Span::styled(format!(" {text} "), theme::badge(tone))
}

/// Label/value line with a cell-accurate label column in muted label style.
pub fn key_value(label: &str, value: Vec<Span<'static>>, label_width: usize) -> Line<'static> {
    let padded = if !label.is_empty() && !value.is_empty() && text::width(label) >= label_width {
        format!("{label} ")
    } else {
        text::pad_cells(label, label_width)
    };
    let mut spans = Vec::with_capacity(value.len() + 1);
    spans.push(Span::styled(padded, theme::label()));
    spans.extend(value);
    Line::from(spans)
}

/// Renders a muted empty-state sentence and optional key-hint line inside `area`.
pub fn empty_state(frame: &mut Frame<'_>, area: Rect, message: &str, hint: Option<&str>) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let target = if area.width > 2 {
        area.inner(Margin::new(1, 0))
    } else {
        area
    };
    let mut lines = vec![Line::styled(message.to_owned(), theme::description())];
    if let Some(hint) = hint.filter(|h| !h.is_empty()) {
        lines.push(Line::from(theme::key_hints(hint)));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), target);
}

/// Renders a horizontal bar meter (`█`/`░`) in the faint token color.
pub fn meter(value: usize, min: usize, max: usize, cells: usize) -> Span<'static> {
    let span = max.saturating_sub(min);
    let filled = if cells == 0 || span == 0 {
        0
    } else {
        let clamped = value.clamp(min, max) - min;
        ((clamped as u128 * cells as u128) / span as u128) as usize
    };
    Span::styled(
        format!("{}{}", "█".repeat(filled), "░".repeat(cells - filled)),
        tokens::fg(Role::TextFaint),
    )
}

pub struct SelectableList;
impl SelectableList {
    /// The caller supplies the same content rectangle used by the List block.
    pub fn render(
        frame: &mut Frame<'_>,
        list: List<'_>,
        area: Rect,
        content: Rect,
        state: &mut ListState,
        count: usize,
        row_height: u16,
    ) -> RenderedRows {
        frame.render_stateful_widget(list, area, state);
        RenderedRows::fixed(content, state.offset(), count, row_height)
    }
}

#[cfg(test)]
#[path = "test/widgets_test.rs"]
mod tests;
