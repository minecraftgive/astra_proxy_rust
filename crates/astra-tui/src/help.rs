//! Token-styled keyboard help overlay generated from the keymap registry (DESIGN.md §2.2).
use crate::client::commands::KEYMAP_GROUPS;
use crate::i18n::t;
use crate::kit::overlay::render_overlay_box;
use crate::kit::text;
use crate::kit::theme::key_hints;
use crate::kit::tokens::{self, Role};
use ratatui::{
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
    Frame,
};

pub fn popup(area: Rect, text: &str) -> Rect {
    crate::kit::layout::content_popup(area, text)
}

/// Render the two-column grouped keymap overlay (DESIGN.md §2.2 & §4).
pub fn render_keymap_overlay(frame: &mut Frame<'_>, area: Rect, scroll: u16) {
    let w = area.width.saturating_sub(4).clamp(32, 92).min(area.width);
    let h = area.height.saturating_sub(4).clamp(8, 24).min(area.height);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    let rect = Rect::new(x, y, w, h);

    let hints = Line::from(key_hints(&format!(
        "↑↓ {} · Esc / ? {}",
        t("scroll"),
        t("close")
    )));
    let inner = render_overlay_box(frame, rect, t("Keyboard"), Role::Accent, Some(hints));
    if inner.width < 12 || inner.height < 2 {
        return;
    }

    let pal = tokens::active();
    let raised = pal.raised_style();
    let key_st = raised.patch(pal.fg(Role::Accent)).add_modifier(Modifier::BOLD);
    let hdr_st = raised.patch(pal.fg(Role::Accent)).add_modifier(Modifier::BOLD);
    let desc_st = raised.patch(pal.fg(Role::TextMuted));
    let g = pal.glyphs();

    let two_col = inner.width >= 68;
    if two_col {
        let col_w = (inner.width.saturating_sub(3)) / 2;
        let mut cx = inner.x + 1;
        let mut cy = inner.y;
        let top = inner.y;
        for group in KEYMAP_GROUPS {
            let needed = 1 + group.bindings.len() as u16;
            if cy > top && cy + needed > inner.bottom() && cx == inner.x + 1 {
                cx = inner.x + 2 + col_w;
                cy = top;
            }
            if cy >= inner.bottom() {
                break;
            }
            frame.render_widget(
                Paragraph::new(Span::styled(t(group.title), hdr_st)),
                Rect::new(cx, cy, col_w, 1),
            );
            cy += 1;
            for &(keys, desc) in group.bindings {
                if cy >= inner.bottom() {
                    break;
                }
                let kw = 15usize.min(col_w.saturating_sub(4) as usize);
                let dw = (col_w as usize).saturating_sub(kw + 1);
                let line = Line::from(vec![
                    Span::styled(text::fit_column(keys, kw), key_st),
                    Span::styled(" ", raised),
                    Span::styled(text::truncate_cells(t(desc), dw, g.ellipsis), desc_st),
                ]);
                frame.render_widget(Paragraph::new(line), Rect::new(cx, cy, col_w, 1));
                cy += 1;
            }
            if cy < inner.bottom() {
                cy += 1;
            }
        }
    } else {
        let mut lines: Vec<Line<'static>> = Vec::new();
        for group in KEYMAP_GROUPS {
            lines.push(Line::styled(t(group.title).to_owned(), hdr_st));
            for &(keys, desc) in group.bindings {
                let kw = 14usize.min(inner.width.saturating_sub(6) as usize);
                let dw = (inner.width as usize).saturating_sub(kw + 3);
                lines.push(Line::from(vec![
                    Span::styled(format!(" {}", text::fit_column(keys, kw)), key_st),
                    Span::styled(" ", raised),
                    Span::styled(text::truncate_cells(t(desc), dw, g.ellipsis), desc_st),
                ]));
            }
            lines.push(Line::raw(""));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .style(raised)
                .scroll((scroll, 0)),
            inner,
        );
    }
}

/// Generic text/operations help renderer (kept for tests & sub-views, restyled to tokens).
#[allow(dead_code)]
pub fn render(
    frame: &mut Frame<'_>,
    area: Rect,
    text_str: &str,
    scroll: u16,
    block: Block<'_>,
    operations: bool,
) {
    frame.render_widget(Clear, area);
    let pal = tokens::active();
    let raised = pal.raised_style();
    if !operations {
        frame.render_widget(
            Paragraph::new(text_str)
                .style(raised)
                .wrap(Wrap { trim: false })
                .scroll((scroll, 0))
                .block(block),
            area,
        );
        return;
    }

    let body = block.inner(area);
    frame.render_widget(block.style(raised), area);
    if body.is_empty() {
        return;
    }

    let key_style = raised.patch(pal.fg(Role::Accent)).add_modifier(Modifier::BOLD);
    let alt_bg = pal.bg(Role::SelSubtle);
    let mut action_index = 0;
    let mut skip = usize::from(scroll);
    let mut y = body.y;
    for line in text_str.lines() {
        let (line, style) = if let Some((k, description)) = line.split_once("  ") {
            let st = if action_index % 2 == 0 {
                raised
            } else {
                raised.patch(alt_bg)
            };
            action_index += 1;
            (
                Line::from(vec![
                    Span::styled(k, key_style),
                    Span::raw("  "),
                    Span::styled(description, pal.fg(Role::TextMuted)),
                ]),
                st,
            )
        } else {
            (Line::styled(line, pal.fg(Role::Text)), raised)
        };
        let paragraph = Paragraph::new(line).style(style).wrap(Wrap { trim: false });
        let height = paragraph.line_count(body.width);
        if skip >= height {
            skip -= height;
            continue;
        }
        let visible = (height - skip).min(usize::from(body.bottom() - y)) as u16;
        frame.render_widget(
            paragraph.scroll((skip as u16, 0)),
            Rect::new(body.x, y, body.width, visible),
        );
        skip = 0;
        y += visible;
        if y == body.bottom() {
            break;
        }
    }
}
