//! Modal overlays: Dialog, Sheet, Drawer, and PaletteFrame (DESIGN.md §4 & §5.1).
use crate::kit::layout::clear_popup;
use crate::kit::text;
use crate::kit::theme::key_hints;
use crate::kit::tokens::{self, Role};
use ratatui::{
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
    Frame,
};

/// Compute top-anchored palette popup rectangle at row 2 (`width = min(76, cols-4)`).
pub fn palette_rect(area: Rect, body_rows: usize) -> Rect {
    let w = area.width.saturating_sub(4).min(76).max(24).min(area.width);
    let max_body = area.height.saturating_sub(6).min(14).max(1);
    let h = ((body_rows as u16).clamp(1, max_body) + 4).min(area.height);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + 2.min(area.height.saturating_sub(h));
    Rect::new(x, y, w, h)
}

/// Compute right-side Sheet rectangle (55% width at `>= 120`, fullscreen `< 120`).
pub fn sheet_rect(area: Rect) -> Rect {
    if area.width >= 120 {
        let w = ((area.width as u32 * 55) / 100) as u16;
        let w = w.max(48).min(area.width);
        Rect::new(area.right().saturating_sub(w), area.y, w, area.height)
    } else {
        area
    }
}

/// Compute bottom Drawer rectangle (~40% height, clamped).
pub fn drawer_rect(area: Rect) -> Rect {
    let h = ((area.height as u32 * 40) / 100) as u16;
    let h = h.clamp(8, area.height.saturating_sub(2).max(1)).min(area.height);
    Rect::new(area.x, area.bottom().saturating_sub(h), area.width, h)
}

/// Render a raised overlay frame with rounded border in `border_role`, clearing underlying cells.
pub fn render_overlay_box(
    f: &mut Frame<'_>,
    area: Rect,
    title: &str,
    border_role: Role,
    bottom_hints: Option<Line<'_>>,
) -> Rect {
    if area.width < 4 || area.height < 3 {
        return Rect::default();
    }
    clear_popup(f, area);
    let pal = tokens::active();
    let g = pal.glyphs();
    let raised = pal.raised_style();
    {
        let buf = f.buffer_mut();
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_symbol(" ").set_style(raised);
                }
            }
        }
    }
    let border_st = raised.patch(pal.fg(border_role));
    let hline = g.hbar.repeat(area.width.saturating_sub(2) as usize);
    f.render_widget(
        Paragraph::new(Span::styled(format!("{}{}{}", g.tl, hline, g.tr), border_st)),
        Rect::new(area.x, area.y, area.width, 1),
    );
    for y in (area.y + 1)..area.bottom().saturating_sub(1) {
        f.render_widget(
            Paragraph::new(Span::styled(g.vbar, border_st)),
            Rect::new(area.x, y, 1, 1),
        );
        f.render_widget(
            Paragraph::new(Span::styled(g.vbar, border_st)),
            Rect::new(area.right() - 1, y, 1, 1),
        );
    }
    f.render_widget(
        Paragraph::new(Span::styled(format!("{}{}{}", g.bl, hline, g.br), border_st)),
        Rect::new(area.x, area.bottom() - 1, area.width, 1),
    );
    if !title.is_empty() {
        let max_w = area.width.saturating_sub(4) as usize;
        let label = format!(" {} ", text::truncate_cells(title, max_w.saturating_sub(2), g.ellipsis));
        let lw = text::width(&label) as u16;
        f.render_widget(
            Paragraph::new(Span::styled(label, raised.add_modifier(Modifier::BOLD))),
            Rect::new(area.x + 2, area.y, lw.min(area.width.saturating_sub(4)), 1),
        );
    }
    if let Some(hints) = bottom_hints {
        let hw = (hints.width() as u16).min(area.width.saturating_sub(4));
        if hw > 0 {
            f.render_widget(
                Paragraph::new(hints).style(raised),
                Rect::new(area.x + 2, area.bottom() - 1, hw, 1),
            );
        }
    }
    Rect::new(
        area.x + 1,
        area.y + 1,
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    )
}

pub struct DialogSpec<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub tone: Role,
    pub cancel_label: &'a str,
    pub confirm_label: &'a str,
    /// `0` = cancel focused (default for destructive actions), `1` = confirm focused.
    pub focus: usize,
    pub footer_hints: &'a str,
    pub destructive: bool,
}

/// Render a centered confirmation dialog in `Role::Raised` and return `(cancel_rect, confirm_rect)`.
pub fn render_dialog(f: &mut Frame<'_>, area: Rect, spec: &DialogSpec<'_>) -> (Rect, Rect) {
    let w = area.width.saturating_sub(4).min(60).max(28).min(area.width);
    let body_w = w.saturating_sub(4).max(1) as usize;
    let body_lines = spec
        .body
        .lines()
        .map(|l| (text::width(l) / body_w.max(1)) + 1)
        .sum::<usize>()
        .clamp(1, 8) as u16;
    let h = (body_lines + 5).min(area.height.saturating_sub(2).max(5)).min(area.height);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    let popup = Rect::new(x, y, w, h);

    let hints = if spec.footer_hints.is_empty() {
        None
    } else {
        Some(Line::from(key_hints(spec.footer_hints)))
    };
    let inner = render_overlay_box(f, popup, spec.title, spec.tone, hints);
    if inner.width < 4 || inner.height < 2 {
        return (Rect::default(), Rect::default());
    }
    let pal = tokens::active();
    let raised = pal.raised_style();
    let text_area = Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height.saturating_sub(2).max(1),
    );
    f.render_widget(
        Paragraph::new(spec.body)
            .style(raised)
            .wrap(Wrap { trim: false }),
        text_area,
    );

    let cancel_txt = format!("[ {} ]", spec.cancel_label);
    let confirm_txt = format!("[ {} ]", spec.confirm_label);
    let cw = text::width(&cancel_txt) as u16;
    let ow = text::width(&confirm_txt) as u16;
    let btn_y = inner.bottom().saturating_sub(1);
    let confirm_x = inner.right().saturating_sub(ow + 1);
    let cancel_x = confirm_x.saturating_sub(cw + 2);

    let cancel_st = if spec.focus == 0 {
        pal.style(Role::OnAccent, Role::AccentBg)
            .add_modifier(Modifier::BOLD)
    } else {
        raised.patch(pal.fg(Role::TextMuted))
    };
    let confirm_st = if spec.focus == 1 {
        let bg_role = if spec.destructive {
            Role::Danger
        } else {
            Role::AccentBg
        };
        pal.style(Role::OnAccent, bg_role)
            .add_modifier(Modifier::BOLD)
    } else if spec.destructive {
        raised.patch(pal.fg(Role::Danger)).add_modifier(Modifier::BOLD)
    } else {
        raised.patch(pal.fg(Role::Accent)).add_modifier(Modifier::BOLD)
    };

    let cancel_rect = Rect::new(cancel_x.max(inner.x), btn_y, cw.min(inner.width), 1);
    let confirm_rect = Rect::new(confirm_x.max(inner.x), btn_y, ow.min(inner.width), 1);
    f.render_widget(Paragraph::new(Span::styled(cancel_txt, cancel_st)), cancel_rect);
    f.render_widget(Paragraph::new(Span::styled(confirm_txt, confirm_st)), confirm_rect);
    (cancel_rect, confirm_rect)
}
