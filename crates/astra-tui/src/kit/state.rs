//! Centered Empty, Loading, Error, and Terminal-Too-Small states (DESIGN.md §4 & §5.1).
use crate::kit::text;
use crate::kit::theme::key_hints;
use crate::kit::tokens::{self, Role};
use ratatui::{
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

/// Centered 3-line empty state: tone glyph + bold title, muted hint, optional key hints.
pub fn render_empty(
    f: &mut Frame<'_>,
    area: Rect,
    glyph: &str,
    title: &str,
    hint: Option<&str>,
    keys: Option<&str>,
    tone: Role,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pal = tokens::active();
    let g = pal.glyphs();
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(3);
    let heading = if glyph.is_empty() {
        title.to_owned()
    } else {
        format!("{glyph} {title}")
    };
    lines.push(Line::styled(
        text::truncate_cells(&heading, area.width as usize, g.ellipsis),
        pal.fg(tone).add_modifier(Modifier::BOLD),
    ));
    if let Some(hint) = hint.filter(|h| !h.is_empty()) {
        lines.push(Line::styled(
            text::truncate_cells(hint, area.width as usize, g.ellipsis),
            pal.fg(Role::TextMuted),
        ));
    }
    if let Some(keys) = keys.filter(|k| !k.is_empty()) {
        lines.push(Line::from(key_hints(keys)));
    }
    let total_h = lines.len() as u16;
    let start_y = area.y + area.height.saturating_sub(total_h) / 2;
    for (idx, line) in lines.into_iter().enumerate() {
        let y = start_y + idx as u16;
        if y >= area.bottom() {
            break;
        }
        let lw = (line.width() as u16).min(area.width);
        let x = area.x + area.width.saturating_sub(lw) / 2;
        f.render_widget(Paragraph::new(line), Rect::new(x, y, lw, 1));
    }
}

/// Centered loading indicator with spinner glyph.
pub fn render_loading(f: &mut Frame<'_>, area: Rect, spinner: &str, label: &str) {
    render_empty(f, area, spinner, label, None, None, Role::Accent);
}

/// Centered error state with danger glyph and optional retry key hint.
pub fn render_error(f: &mut Frame<'_>, area: Rect, message: &str, keys: Option<&str>) {
    let fail = tokens::glyphs().fail;
    render_empty(f, area, fail, message, None, keys, Role::Danger);
}

/// Minimum viewport guard (`< 60 cols or < 16 rows` per DESIGN.md §5.1).
pub fn render_too_small(f: &mut Frame<'_>, area: Rect) {
    let warn = tokens::glyphs().warn;
    let title = crate::i18n::t("Terminal too small (need 60×16)");
    let size = format!("{}×{}", area.width, area.height);
    render_empty(f, area, warn, title, Some(&size), None, Role::Warning);
}

/// Convenience helper for centered single-line muted text.
pub fn render_muted_line(f: &mut Frame<'_>, area: Rect, message: &str) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pal = tokens::active();
    let truncated = text::truncate_cells(message, area.width as usize, pal.glyphs().ellipsis);
    f.render_widget(
        Paragraph::new(Span::styled(truncated, pal.fg(Role::TextMuted))),
        Rect::new(area.x, area.y, area.width, 1),
    );
}
