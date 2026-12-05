use ratatui::{
    layout::Rect,
    widgets::{Paragraph, Wrap},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowGeometry {
    pub index: usize,
    pub area: Rect,
}

#[derive(Clone, Debug, Default)]
pub struct RenderedRows {
    pub offset: usize,
    pub visible_capacity: usize,
    pub rows: Vec<RowGeometry>,
}

impl RenderedRows {
    /// `content` is the actual body after borders and headers were removed.
    /// Uses the offset returned by Ratatui's stateful renderer.
    pub fn fixed(content: Rect, offset: usize, count: usize, height: u16) -> Self {
        let capacity = if content.width == 0 || height == 0 {
            0
        } else {
            content.height as usize / height as usize
        };
        let rows = (0..capacity.min(count.saturating_sub(offset)))
            .map(|visible| RowGeometry {
                index: offset + visible,
                area: Rect::new(
                    content.x,
                    content.y.saturating_add(visible as u16 * height),
                    content.width,
                    height,
                ),
            })
            .collect();
        Self {
            offset,
            visible_capacity: capacity,
            rows,
        }
    }
}

pub struct HitMap<A> {
    entries: Vec<(Rect, A)>,
}

impl<A> Default for HitMap<A> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<A> HitMap<A> {
    pub fn clear(&mut self) {
        self.entries.clear();
    }
    pub fn insert(&mut self, area: Rect, action: A) {
        if area.width > 0 && area.height > 0 {
            self.entries.push((area, action));
        }
    }
    pub fn hit(&self, x: u16, y: u16) -> Option<&A> {
        self.entries
            .iter()
            .rev()
            .find(|(area, _)| area.contains((x, y).into()))
            .map(|(_, action)| action)
    }
    pub fn bind_rows(&mut self, rows: &RenderedRows, action: impl Fn(usize) -> A) {
        for row in &rows.rows {
            self.insert(row.area, action(row.index));
        }
    }
}

impl<A> std::ops::Deref for HitMap<A> {
    type Target = [(Rect, A)];
    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Width {
    Narrow,
    Medium,
    Wide,
}

impl Width {
    pub fn of(columns: u16) -> Self {
        if columns < 80 {
            Self::Narrow
        } else if columns < 120 {
            Self::Medium
        } else {
            Self::Wide
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Height {
    Short,
    Regular,
    Tall,
}

impl Height {
    pub fn of(rows: u16) -> Self {
        if rows < 24 {
            Self::Short
        } else if rows < 36 {
            Self::Regular
        } else {
            Self::Tall
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    Center,
    UpperThird,
}

pub fn clear_popup(frame: &mut ratatui::Frame<'_>, popup: Rect) {
    if popup.width == 0 || popup.height == 0 {
        return;
    }
    if popup.x > frame.area().x {
        let prev_x = popup.x - 1;
        let buf = frame.buffer_mut();
        for y in popup.y..popup.bottom() {
            if let Some(cell) = buf.cell_mut((prev_x, y)) {
                if super::text::width(cell.symbol()) > 1 {
                    cell.set_symbol(" ");
                }
            }
        }
    }
    frame.render_widget(ratatui::widgets::Clear, popup);
}

pub fn popup(area: Rect, content_width: u16, content_height: u16, anchor: Anchor) -> Rect {
    let preferred_width = content_width.saturating_add(4).clamp(28, 76);
    let width = area
        .width
        .saturating_sub(4)
        .min(preferred_width)
        .max(1)
        .min(area.width);
    let max_height = area.height.saturating_sub(2).max(1).min(area.height);
    let height = content_height
        .saturating_add(2)
        .min(max_height)
        .max(1)
        .min(area.height);
    let slack_x = area.width.saturating_sub(width);
    let slack_y = area.height.saturating_sub(height);
    let y_offset = match anchor {
        Anchor::Center => slack_y / 2,
        Anchor::UpperThird => {
            if slack_y >= 2 {
                (slack_y / 3).max(1)
            } else {
                slack_y / 3
            }
        }
    };
    Rect::new(area.x + slack_x / 2, area.y + y_offset, width, height)
}

pub fn content_popup(area: Rect, text: &str) -> Rect {
    let content_width = ratatui::text::Text::from(text)
        .width()
        .min(u16::MAX as usize) as u16;
    let width = area
        .width
        .saturating_sub(4)
        .min(content_width.saturating_add(4).clamp(28, 76))
        .max(1)
        .min(area.width);
    let content_height = (Paragraph::new(text)
        .wrap(Wrap { trim: false })
        .line_count(width.saturating_sub(2).max(1)) as u16)
        .min(17);
    popup(area, content_width, content_height, Anchor::Center)
}

/// Splits `area` into `(left, right)` according to the responsive dual-pane breakpoints:
/// - `>= 110 cols`: 34% / 66%
/// - `85..=109 cols`: 40% / 60%
/// - `< 85 cols`: single-pane collapsed view showing only the focused pane
pub fn split_dual_pane(
    area: Rect,
    focus_left: bool,
) -> (
    Option<Rect>,
    Option<Rect>,
    crate::client::navigation::ResponsiveLayout,
) {
    use crate::client::navigation::{responsive_layout, ResponsiveLayout};
    use ratatui::layout::{Constraint, Layout};
    let layout = responsive_layout(area.width);
    match layout {
        ResponsiveLayout::Wide {
            left_percent,
            right_percent,
        }
        | ResponsiveLayout::Compact {
            left_percent,
            right_percent,
        } => {
            let chunks = Layout::horizontal([
                Constraint::Percentage(left_percent),
                Constraint::Percentage(right_percent),
            ])
            .split(area);
            (Some(chunks[0]), Some(chunks[1]), layout)
        }
        ResponsiveLayout::SinglePane => {
            if focus_left {
                (Some(area), None, layout)
            } else {
                (None, Some(area), layout)
            }
        }
    }
}

#[cfg(test)]
#[path = "test/layout_test.rs"]
mod tests;
