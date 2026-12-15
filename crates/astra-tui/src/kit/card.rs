//! Density-aware Panel / Card and MetricCard components (DESIGN.md §3.5 & §4).
use crate::kit::text;
use crate::kit::tokens::{self, Role};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

/// Inline segmented tab item rendered inside a card's top border / title rule.
#[derive(Clone, Debug)]
pub struct SegmentTab {
    pub label: String,
    pub dirty: bool,
}

impl SegmentTab {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            dirty: false,
        }
    }

    pub fn dirty(mut self, dirty: bool) -> Self {
        self.dirty = dirty;
        self
    }
}

/// Output of rendering a [`Card`]: inner content rectangle plus clickable hit areas for segment tabs.
pub struct CardLayout {
    pub inner: Rect,
    pub segment_hits: Vec<(Rect, usize)>,
}

/// Density-aware panel container:
/// - **Comfortable**: rounded border (`╭╮╰╯`), border in `Role::Accent` when focused else `Role::Line`.
/// - **Compact**: borderless top title rule `── Title ──────` saving horizontal & vertical cells.
pub struct Card<'a> {
    title: String,
    focused: bool,
    border_role: Option<Role>,
    segments: Option<(&'a [SegmentTab], usize)>,
    right: Vec<Span<'static>>,
    bottom_hints: Option<Line<'a>>,
    force_border: bool,
}

impl<'a> Card<'a> {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            focused: false,
            border_role: None,
            segments: None,
            right: Vec::new(),
            bottom_hints: None,
            force_border: false,
        }
    }

    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    pub fn border_role(mut self, role: Role) -> Self {
        self.border_role = Some(role);
        self
    }

    pub fn segments(mut self, items: &'a [SegmentTab], active: usize) -> Self {
        self.segments = Some((items, active));
        self
    }

    pub fn right(mut self, spans: Vec<Span<'static>>) -> Self {
        self.right = spans;
        self
    }

    pub fn bottom_hints(mut self, line: Line<'a>) -> Self {
        self.bottom_hints = Some(line);
        self
    }

    pub fn force_border(mut self, force: bool) -> Self {
        self.force_border = force;
        self
    }

    pub fn render(self, f: &mut Frame<'_>, area: Rect) -> CardLayout {
        if area.width < 3 || area.height < 2 {
            return CardLayout {
                inner: Rect::default(),
                segment_hits: Vec::new(),
            };
        }
        let pal = tokens::active();
        let g = pal.glyphs();
        let comfy = self.force_border
            || pal.density.is_comfortable()
            || (pal.high_contrast && self.focused);

        let mut title_spans: Vec<(Span<'static>, Option<usize>)> = Vec::new();
        if !self.title.is_empty() {
            let st = if self.focused {
                if comfy {
                    pal.fg(Role::Text).add_modifier(Modifier::BOLD)
                } else {
                    pal.fg(Role::Accent).add_modifier(Modifier::BOLD)
                }
            } else {
                let mut s = pal.fg(Role::TextMuted);
                if !comfy {
                    s = s.add_modifier(Modifier::BOLD);
                }
                s
            };
            title_spans.push((Span::styled(format!(" {} ", self.title), st), None));
        }

        if let Some((segs, active_idx)) = self.segments {
            for (idx, seg) in segs.iter().enumerate() {
                if idx > 0 || !self.title.is_empty() {
                    title_spans.push((Span::styled(g.vbar.to_owned(), pal.fg(Role::Line)), None));
                }
                let is_active = idx == active_idx;
                let base = if is_active {
                    pal.fg(Role::Accent)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                } else {
                    pal.fg(Role::TextMuted)
                };
                if seg.dirty {
                    let label = format!(" {} ", seg.label);
                    title_spans.push((Span::styled(label, base), Some(idx)));
                    title_spans.push((
                        Span::styled(
                            format!("{} ", g.running),
                            pal.fg(Role::Warning).add_modifier(Modifier::BOLD),
                        ),
                        Some(idx),
                    ));
                } else {
                    title_spans.push((Span::styled(format!(" {} ", seg.label), base), Some(idx)));
                }
            }
        }

        let border_style = match self.border_role {
            Some(role) => pal.fg(role),
            None => pal.fg(if self.focused {
                Role::Accent
            } else {
                Role::Line
            }),
        };

        let mut segment_hits: Vec<(Rect, usize)> = Vec::new();

        if comfy {
            // Fill card surface if non-transparent.
            let surf_bg = pal.surface;
            if surf_bg != ratatui::style::Color::Reset {
                let surf = Style::default().bg(surf_bg);
                let buf = f.buffer_mut();
                for y in area.y..area.bottom() {
                    for x in area.x..area.right() {
                        if let Some(cell) = buf.cell_mut((x, y)) {
                            cell.set_style(surf);
                        }
                    }
                }
            }

            let hline = g.hbar.repeat(area.width.saturating_sub(2) as usize);
            let top_line = format!("{}{}{}", g.tl, hline, g.tr);
            let bot_line = format!("{}{}{}", g.bl, hline, g.br);
            f.render_widget(
                Paragraph::new(Span::styled(top_line, border_style)),
                Rect::new(area.x, area.y, area.width, 1),
            );
            for y in (area.y + 1)..area.bottom().saturating_sub(1) {
                f.render_widget(
                    Paragraph::new(Span::styled(g.vbar, border_style)),
                    Rect::new(area.x, y, 1, 1),
                );
                f.render_widget(
                    Paragraph::new(Span::styled(g.vbar, border_style)),
                    Rect::new(area.right() - 1, y, 1, 1),
                );
            }
            if area.height >= 2 {
                f.render_widget(
                    Paragraph::new(Span::styled(bot_line, border_style)),
                    Rect::new(area.x, area.bottom() - 1, area.width, 1),
                );
            }

            // Render title + segment tabs inside top border.
            let max_title_w = area.width.saturating_sub(4);
            let mut cur_x = area.x + 2;
            let limit_x = area.x + 2 + max_title_w;
            for (span, seg_idx) in title_spans {
                let w = text::width(&span.content) as u16;
                if cur_x >= limit_x || w == 0 {
                    break;
                }
                let avail = limit_x.saturating_sub(cur_x);
                let draw_w = w.min(avail);
                let rect = Rect::new(cur_x, area.y, draw_w, 1);
                let content = if w > avail {
                    text::truncate_cells(&span.content, avail as usize, g.ellipsis)
                } else {
                    span.content.to_string()
                };
                f.render_widget(Paragraph::new(Span::styled(content, span.style)), rect);
                if let Some(idx) = seg_idx {
                    if let Some((prev, prev_idx)) = segment_hits.last_mut() {
                        if *prev_idx == idx {
                            prev.width = prev.width.saturating_add(draw_w);
                        } else {
                            segment_hits.push((rect, idx));
                        }
                    } else {
                        segment_hits.push((rect, idx));
                    }
                }
                cur_x = cur_x.saturating_add(draw_w);
            }

            // Right accessory on top border.
            if !self.right.is_empty() {
                let right_line = Line::from(self.right);
                let rw = right_line.width() as u16;
                let rx = area.right().saturating_sub(rw + 2);
                if rx > cur_x {
                    f.render_widget(Paragraph::new(right_line), Rect::new(rx, area.y, rw, 1));
                }
            }

            // Optional bottom hints inside bottom border.
            if let Some(hints) = self.bottom_hints {
                let hw = (hints.width() as u16).min(area.width.saturating_sub(4));
                if hw > 0 && area.height >= 2 {
                    f.render_widget(
                        Paragraph::new(hints),
                        Rect::new(area.x + 2, area.bottom() - 1, hw, 1),
                    );
                }
            }

            let inner = Rect::new(
                area.x.saturating_add(1),
                area.y.saturating_add(1),
                area.width.saturating_sub(2),
                area.height.saturating_sub(2),
            );
            CardLayout {
                inner,
                segment_hits,
            }
        } else {
            // Compact density: borderless top title rule `─ Title ───────`.
            let rule = g.hbar.repeat(area.width as usize);
            f.render_widget(
                Paragraph::new(Span::styled(rule, pal.fg(Role::Line))),
                Rect::new(area.x, area.y, area.width, 1),
            );

            let max_title_w = area.width.saturating_sub(2);
            let mut cur_x = area.x + 1;
            let limit_x = area.x + 1 + max_title_w;
            for (span, seg_idx) in title_spans {
                let w = text::width(&span.content) as u16;
                if cur_x >= limit_x || w == 0 {
                    break;
                }
                let avail = limit_x.saturating_sub(cur_x);
                let draw_w = w.min(avail);
                let rect = Rect::new(cur_x, area.y, draw_w, 1);
                let content = if w > avail {
                    text::truncate_cells(&span.content, avail as usize, g.ellipsis)
                } else {
                    span.content.to_string()
                };
                f.render_widget(Paragraph::new(Span::styled(content, span.style)), rect);
                if let Some(idx) = seg_idx {
                    if let Some((prev, prev_idx)) = segment_hits.last_mut() {
                        if *prev_idx == idx {
                            prev.width = prev.width.saturating_add(draw_w);
                        } else {
                            segment_hits.push((rect, idx));
                        }
                    } else {
                        segment_hits.push((rect, idx));
                    }
                }
                cur_x = cur_x.saturating_add(draw_w);
            }

            if !self.right.is_empty() {
                let right_line = Line::from(self.right);
                let rw = right_line.width() as u16;
                let rx = area.right().saturating_sub(rw + 1);
                if rx > cur_x {
                    f.render_widget(Paragraph::new(right_line), Rect::new(rx, area.y, rw, 1));
                }
            }

            let inner = Rect::new(
                area.x,
                area.y.saturating_add(1),
                area.width,
                area.height.saturating_sub(1),
            );
            CardLayout {
                inner,
                segment_hits,
            }
        }
    }
}

/// Compact or comfortable metric tile with label, bold value, sub line, and optional sparkline.
pub struct MetricCard<'a> {
    pub label: &'a str,
    pub value: String,
    pub value_role: Role,
    pub sub: String,
    pub spark: Option<(&'a [u64], Role)>,
}

impl<'a> MetricCard<'a> {
    pub fn render(self, f: &mut Frame<'_>, area: Rect) {
        if area.width < 4 || area.height < 2 {
            return;
        }
        let pal = tokens::active();
        let g = pal.glyphs();
        let card = Card::new(self.label).render(f, area);
        let r = card.inner;
        if r.width == 0 || r.height == 0 {
            return;
        }
        let pad_x = u16::from(r.width > 4);
        let x = r.x + pad_x;
        let w = r.width.saturating_sub(pad_x * 2) as usize;
        let val_w = text::width(&self.value);
        let mut line0 = vec![Span::styled(
            text::truncate_cells(&self.value, w, g.ellipsis),
            pal.fg(self.value_role).add_modifier(Modifier::BOLD),
        )];
        if !self.sub.is_empty() && w > val_w + 2 {
            let sub_w = w.saturating_sub(val_w + 1);
            line0.push(Span::raw(" "));
            line0.push(Span::styled(
                text::truncate_cells(&self.sub, sub_w, g.ellipsis),
                pal.fg(Role::TextFaint),
            ));
        }
        f.render_widget(
            Paragraph::new(Line::from(line0)),
            Rect::new(x, r.y, w as u16, 1),
        );
        if let Some((samples, role)) = self.spark {
            if r.height >= 2 && w >= 4 {
                crate::kit::chart::render_sparkline(
                    f,
                    Rect::new(x, r.y + 1, w as u16, 1),
                    samples,
                    role,
                );
            }
        }
    }
}

/// Render a vertical subtle divider `│` in compact multi-pane splits.
pub fn render_vdivider(f: &mut Frame<'_>, x: u16, y: u16, height: u16) {
    if height == 0 {
        return;
    }
    let pal = tokens::active();
    let vbar = pal.glyphs().vbar;
    let st = pal.fg(Role::Line);
    for row in y..y.saturating_add(height) {
        f.render_widget(Paragraph::new(Span::styled(vbar, st)), Rect::new(x, row, 1, 1));
    }
}
