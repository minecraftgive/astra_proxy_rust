//! Sparkline, dual-series traffic chart, block area chart, and meter bar (DESIGN.md §4).
use crate::kit::badge::format_rate;
use crate::kit::text;
use crate::kit::tokens::{self, Role};
use ratatui::{
    layout::Rect,
    text::Span,
    widgets::Paragraph,
    Frame,
};

/// Single-row sparkline (`▁▂▃▄▅▆▇█` or ASCII fallback).
pub fn render_sparkline(f: &mut Frame<'_>, area: Rect, samples: &[u64], role: Role) {
    if area.width == 0 || area.height == 0 || samples.is_empty() {
        return;
    }
    let pal = tokens::active();
    let spark = pal.glyphs().spark;
    let w = area.width as usize;
    let slice = if samples.len() > w {
        &samples[samples.len() - w..]
    } else {
        samples
    };
    let max_v = slice.iter().copied().max().unwrap_or(1).max(1);
    let min_v = slice.iter().copied().min().unwrap_or(0);
    let base = (min_v as f64) * 0.8;
    let span = (max_v as f64 - base).max(1.0);
    let mut out = String::with_capacity(w * 3);
    for _ in 0..w.saturating_sub(slice.len()) {
        out.push(' ');
    }
    for &v in slice {
        let idx = ((((v as f64) - base) / span) * 7.0).round().clamp(0.0, 7.0) as usize;
        out.push_str(spark[idx]);
    }
    f.render_widget(
        Paragraph::new(Span::styled(out, pal.fg(role))),
        Rect::new(area.x, area.y, area.width, 1),
    );
}

/// Multi-row block-element area chart (8 sub-levels per terminal row).
pub fn render_block_area(
    f: &mut Frame<'_>,
    area: Rect,
    samples: &[u64],
    role: Role,
    max_override: Option<u64>,
) {
    render_block_area_scaled(f, area, samples, role, max_override.map(|m| (0, m)));
}

/// Multi-row block-element area chart with explicit `(min, max)` Y-axis range.
pub fn render_block_area_scaled(
    f: &mut Frame<'_>,
    area: Rect,
    samples: &[u64],
    role: Role,
    range: Option<(u64, u64)>,
) {
    if area.width == 0 || area.height == 0 || samples.is_empty() {
        return;
    }
    let pal = tokens::active();
    let spark = pal.glyphs().spark;
    let w = area.width as usize;
    let h = area.height as usize;

    let mut resampled = Vec::with_capacity(w);
    for i in 0..w {
        let idx = (i * samples.len()) / w;
        resampled.push(samples[idx.min(samples.len() - 1)]);
    }
    let (min_v, max_v) = match range {
        Some((lo, hi)) => (lo, hi.max(lo.saturating_add(1))),
        None => (
            0,
            resampled.iter().copied().max().unwrap_or(1).max(1),
        ),
    };
    let span = (max_v - min_v) as f64;
    let style = pal.fg(role);
    let buf = f.buffer_mut();

    for (col, &v) in resampled.iter().enumerate() {
        let ratio = ((v.saturating_sub(min_v) as f64) / span).clamp(0.0, 1.0);
        let mut units = ((ratio * (h * 8) as f64).round() as usize).min(h * 8);
        if v > min_v && units == 0 {
            units = 1;
        }
        for row_rev in 0..h {
            if units == 0 {
                break;
            }
            let u = units.min(8);
            let y = area.y + (h - 1 - row_rev) as u16;
            let x = area.x + col as u16;
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol(spark[u - 1]).set_style(style);
            }
            units -= u;
        }
    }
}

/// Dual-series traffic chart (DESIGN.md §4):
/// - Download (`Role::Download`, cyan) area on top (2/3 height)
/// - Upload (`Role::Upload`, violet) area below (1/3 height)
/// - Peak rate annotation top-right.
pub fn render_dual_traffic(f: &mut Frame<'_>, area: Rect, down: &[u64], up: &[u64]) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pal = tokens::active();
    if area.height < 3 {
        render_block_area(f, area, down, Role::Download, None);
    } else {
        let up_h = ((area.height as f32 / 3.0).round() as u16).max(1);
        let down_h = area.height.saturating_sub(up_h).max(1);
        render_block_area(
            f,
            Rect::new(area.x, area.y, area.width, down_h),
            down,
            Role::Download,
            None,
        );
        render_block_area(
            f,
            Rect::new(area.x, area.y + down_h, area.width, up_h),
            up,
            Role::Upload,
            None,
        );
    }

    // Peak rate label top-right.
    let w = area.width as usize;
    let peak = down
        .iter()
        .rev()
        .take(w)
        .copied()
        .max()
        .unwrap_or(0)
        .max(up.iter().rev().take(w).copied().max().unwrap_or(0));
    if peak > 0 && area.width >= 10 {
        let label = format_rate(peak, true);
        let lw = text::width(&label) as u16;
        if lw < area.width {
            f.render_widget(
                Paragraph::new(Span::styled(label, pal.fg(Role::TextFaint))),
                Rect::new(area.right().saturating_sub(lw), area.y, lw, 1),
            );
        }
    }
}

/// Proportion / meter bar (`████░░░░ 42%`).
pub fn meter_span(value: usize, max: usize, cells: usize, show_pct: bool) -> Span<'static> {
    let pal = tokens::active();
    let (full, empty) = if pal.unicode {
        ("█", "░")
    } else {
        ("#", ".")
    };
    let filled = if cells == 0 || max == 0 {
        0
    } else {
        ((value.min(max) as u128 * cells as u128) / max as u128) as usize
    };
    let bar = format!(
        "{}{}",
        full.repeat(filled),
        empty.repeat(cells.saturating_sub(filled))
    );
    let text = if show_pct && max > 0 {
        let pct = ((value.min(max) as u128 * 100) / max as u128) as usize;
        format!("{bar} {pct}%")
    } else {
        bar
    };
    Span::styled(text, pal.fg(Role::Accent))
}
