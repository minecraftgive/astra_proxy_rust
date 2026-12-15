//! Priority-responsive DataTable component (DESIGN.md §4 & §5.1).
use crate::kit::layout::{RenderedRows, RowGeometry};
use crate::kit::text;
use crate::kit::tokens::{self, Role};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Right,
    Center,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnWidth {
    Fixed(u16),
    Flex { weight: u16, min: u16 },
}

#[derive(Clone, Debug)]
pub struct Column {
    pub title: String,
    pub width: ColumnWidth,
    /// Column priority `1` (highest, always kept) .. `4` (wide terminals only).
    pub priority: u8,
    pub align: Align,
    pub middle_truncate: bool,
}

impl Column {
    pub fn fixed(title: impl Into<String>, width: u16) -> Self {
        Self {
            title: title.into(),
            width: ColumnWidth::Fixed(width),
            priority: 1,
            align: Align::Left,
            middle_truncate: false,
        }
    }

    pub fn flex(title: impl Into<String>, weight: u16, min: u16) -> Self {
        Self {
            title: title.into(),
            width: ColumnWidth::Flex { weight, min },
            priority: 1,
            align: Align::Left,
            middle_truncate: false,
        }
    }

    pub fn priority(mut self, pri: u8) -> Self {
        self.priority = pri.clamp(1, 4);
        self
    }

    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    pub fn middle_truncate(mut self) -> Self {
        self.middle_truncate = true;
        self
    }
}

#[derive(Clone, Debug)]
pub struct CellVal {
    pub text: String,
    pub style: Style,
}

impl CellVal {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            style: tokens::fg(Role::Text),
        }
    }

    pub fn styled(text: impl Into<String>, style: Style) -> Self {
        Self {
            text: text.into(),
            style,
        }
    }

    pub fn role(text: impl Into<String>, role: Role) -> Self {
        Self {
            text: text.into(),
            style: tokens::fg(role),
        }
    }
}

pub struct TableOptions<'a> {
    pub selected: Option<usize>,
    pub focused: bool,
    pub show_header: bool,
    pub sort_col: Option<(usize, bool)>, // (column_index, ascending)
    pub footer: Option<&'a str>,
    pub empty_glyph: &'a str,
    pub empty_title: &'a str,
    pub empty_hint: Option<&'a str>,
    pub empty_keys: Option<&'a str>,
}

impl<'a> Default for TableOptions<'a> {
    fn default() -> Self {
        Self {
            selected: None,
            focused: false,
            show_header: true,
            sort_col: None,
            footer: None,
            empty_glyph: "—",
            empty_title: "",
            empty_hint: None,
            empty_keys: None,
        }
    }
}

fn format_cell(s: &str, width: usize, align: Align, mid: bool) -> String {
    if width == 0 {
        return String::new();
    }
    let truncated = if mid {
        text::truncate_middle(s, width)
    } else {
        text::truncate_cells(s, width, tokens::glyphs().ellipsis)
    };
    let w = text::width(&truncated);
    let gap = width.saturating_sub(w);
    match align {
        Align::Left => format!("{truncated}{}", " ".repeat(gap)),
        Align::Right => format!("{}{truncated}", " ".repeat(gap)),
        Align::Center => {
            let left = gap / 2;
            let right = gap - left;
            format!("{}{truncated}{}", " ".repeat(left), " ".repeat(right))
        }
    }
}

/// Select visible columns and compute their widths for `total_width`.
pub fn resolve_columns(cols: &[Column], total_width: u16) -> Vec<(usize, u16)> {
    if cols.is_empty() || total_width == 0 {
        return Vec::new();
    }
    let max_pri: u8 = if total_width >= 160 {
        4
    } else if total_width >= 100 {
        3
    } else if total_width >= 56 {
        2
    } else {
        1
    };
    let mut active: Vec<usize> = cols
        .iter()
        .enumerate()
        .filter(|(_, c)| c.priority <= max_pri)
        .map(|(i, _)| i)
        .collect();
    if active.is_empty() {
        active.push(0);
    }
    let gap: u16 = 1;
    let min_sum = |indices: &[usize]| -> u16 {
        let base: u16 = indices
            .iter()
            .map(|&i| match cols[i].width {
                ColumnWidth::Fixed(w) => w,
                ColumnWidth::Flex { min, .. } => min,
            })
            .sum();
        base.saturating_add(gap.saturating_mul(indices.len().saturating_sub(1) as u16))
    };

    // Drop lowest-importance columns (> P1) until minimum widths fit.
    while active.len() > 1 && min_sum(&active) > total_width {
        let worst_pos = active
            .iter()
            .enumerate()
            .max_by_key(|&(pos, &i)| (cols[i].priority, pos))
            .map(|(pos, _)| pos)
            .unwrap();
        if cols[active[worst_pos]].priority <= 1 {
            break;
        }
        active.remove(worst_pos);
    }

    let total_gaps = gap.saturating_mul(active.len().saturating_sub(1) as u16);
    let fixed_total: u16 = active
        .iter()
        .map(|&i| match cols[i].width {
            ColumnWidth::Fixed(w) => w,
            ColumnWidth::Flex { .. } => 0,
        })
        .sum();
    let flex_weight_sum: u32 = active
        .iter()
        .map(|&i| match cols[i].width {
            ColumnWidth::Flex { weight, .. } => u32::from(weight.max(1)),
            ColumnWidth::Fixed(_) => 0,
        })
        .sum();
    let free = total_width.saturating_sub(fixed_total.saturating_add(total_gaps));

    let mut widths: Vec<u16> = active
        .iter()
        .map(|&i| match cols[i].width {
            ColumnWidth::Fixed(w) => w,
            ColumnWidth::Flex { weight, min } => {
                if flex_weight_sum == 0 {
                    min
                } else {
                    let alloc = ((u32::from(free) * u32::from(weight.max(1))) / flex_weight_sum) as u16;
                    alloc.max(min)
                }
            }
        })
        .collect();

    // Clamp or distribute remaining slack.
    let used: u16 = widths.iter().copied().sum::<u16>().saturating_add(total_gaps);
    if used < total_width {
        if let Some(pos) = active
            .iter()
            .position(|&i| matches!(cols[i].width, ColumnWidth::Flex { .. }))
        {
            widths[pos] = widths[pos].saturating_add(total_width - used);
        }
    } else if used > total_width {
        let mut excess = used - total_width;
        for w in widths.iter_mut().rev() {
            if excess == 0 {
                break;
            }
            let shrink = excess.min(w.saturating_sub(2));
            *w -= shrink;
            excess -= shrink;
        }
    }

    active.into_iter().zip(widths).collect()
}

/// Render a priority-responsive data table and return visible row hit geometry.
pub fn render_table(
    f: &mut Frame<'_>,
    area: Rect,
    cols: &[Column],
    rows: &[Vec<CellVal>],
    opts: &TableOptions<'_>,
) -> RenderedRows {
    if area.width == 0 || area.height == 0 {
        return RenderedRows::default();
    }
    let pal = tokens::active();
    let pad_x = u16::from(area.width > 6 && pal.density.is_comfortable());
    let inner_x = area.x + pad_x;
    let inner_w = area.width.saturating_sub(pad_x * 2);
    let resolved = resolve_columns(cols, inner_w);
    if resolved.is_empty() {
        return RenderedRows::default();
    }

    let mut y = area.y;
    if opts.show_header && y < area.bottom() {
        let mut spans = Vec::with_capacity(resolved.len() * 2);
        let hdr_st = pal.fg(Role::TextFaint).add_modifier(Modifier::BOLD);
        for (pos, &(col_idx, w)) in resolved.iter().enumerate() {
            if pos > 0 {
                spans.push(Span::raw(" "));
            }
            let col = &cols[col_idx];
            let title = if let Some((sc, asc)) = opts.sort_col {
                if sc == col_idx {
                    format!("{} {}", col.title, if asc { "▲" } else { "▼" })
                } else {
                    col.title.clone()
                }
            } else {
                col.title.clone()
            };
            spans.push(Span::styled(
                format_cell(&title, w as usize, col.align, false),
                hdr_st,
            ));
        }
        f.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(inner_x, y, inner_w, 1),
        );
        y += 1;
    }

    let footer_h = u16::from(opts.footer.is_some() && area.bottom() > y + 1);
    let body_h = area.bottom().saturating_sub(y + footer_h) as usize;

    if rows.is_empty() {
        if !opts.empty_title.is_empty() && body_h > 0 {
            crate::kit::state::render_empty(
                f,
                Rect::new(area.x, y, area.width, body_h as u16),
                opts.empty_glyph,
                opts.empty_title,
                opts.empty_hint,
                opts.empty_keys,
                Role::TextFaint,
            );
        }
        if let Some(footer) = opts.footer {
            if footer_h > 0 {
                f.render_widget(
                    Paragraph::new(Span::styled(
                        text::truncate_cells(footer, inner_w as usize, pal.glyphs().ellipsis),
                        pal.fg(Role::TextFaint),
                    )),
                    Rect::new(inner_x, area.bottom() - 1, inner_w, 1),
                );
            }
        }
        return RenderedRows::default();
    }

    let start = if let Some(sel) = opts.selected {
        if body_h == 0 || rows.len() <= body_h {
            0
        } else {
            sel.saturating_sub(body_h / 2)
                .min(rows.len().saturating_sub(body_h))
        }
    } else {
        0
    };

    let sel_focused_st = pal
        .style(Role::OnAccent, Role::AccentBg)
        .add_modifier(Modifier::BOLD);
    let sel_unfocused_st = pal.bg(Role::SelSubtle);

    let mut geometries = Vec::with_capacity(body_h.min(rows.len().saturating_sub(start)));

    for visible in 0..body_h {
        let row_idx = start + visible;
        if row_idx >= rows.len() {
            break;
        }
        let row_y = y + visible as u16;
        let row_rect = Rect::new(area.x, row_y, area.width, 1);
        let is_sel = opts.selected == Some(row_idx);

        // Fill full row width for selection background.
        if is_sel {
            let fill_st = if opts.focused {
                sel_focused_st
            } else {
                sel_unfocused_st
            };
            f.render_widget(
                Paragraph::new(" ".repeat(area.width as usize)).style(fill_st),
                row_rect,
            );
        }

        let row_cells = &rows[row_idx];
        let mut spans = Vec::with_capacity(resolved.len() * 2);
        for (pos, &(col_idx, w)) in resolved.iter().enumerate() {
            if pos > 0 {
                let gap_st = if is_sel {
                    if opts.focused {
                        sel_focused_st
                    } else {
                        sel_unfocused_st
                    }
                } else {
                    Style::default()
                };
                spans.push(Span::styled(" ", gap_st));
            }
            let col = &cols[col_idx];
            let (raw, cell_st) = row_cells
                .get(col_idx)
                .map(|c| (c.text.as_str(), c.style))
                .unwrap_or(("", Style::default()));
            let formatted = format_cell(raw, w as usize, col.align, col.middle_truncate);
            let final_st = if is_sel {
                if opts.focused {
                    sel_focused_st
                } else {
                    cell_st.patch(sel_unfocused_st)
                }
            } else {
                cell_st
            };
            spans.push(Span::styled(formatted, final_st));
        }
        f.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(inner_x, row_y, inner_w, 1),
        );
        geometries.push(RowGeometry {
            index: row_idx,
            area: row_rect,
        });
    }

    if let Some(footer) = opts.footer {
        if footer_h > 0 {
            f.render_widget(
                Paragraph::new(Span::styled(
                    text::truncate_cells(footer, inner_w as usize, pal.glyphs().ellipsis),
                    pal.fg(Role::TextFaint),
                )),
                Rect::new(inner_x, area.bottom() - 1, inner_w, 1),
            );
        }
    }

    RenderedRows {
        offset: start,
        visible_capacity: body_h,
        rows: geometries,
    }
}
