//! Semantic badges, status dots, latency tiers, protocol tokens, and shared number formatters.
use crate::kit::theme::Tone;
use crate::kit::tokens::{self, Role};
use ratatui::{
    style::{Modifier, Style},
    text::Span,
};

/// Shared latency tier classification (DESIGN.md §3.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LatencyTier {
    Fast,
    Medium,
    Slow,
    Failed,
    Untested,
    Testing,
}

impl LatencyTier {
    pub fn from_ms(ms: Option<u64>, failed: bool, testing: bool) -> Self {
        if testing {
            Self::Testing
        } else if failed {
            Self::Failed
        } else {
            match ms {
                None => Self::Untested,
                Some(0..=200) => Self::Fast,
                Some(201..=500) => Self::Medium,
                Some(_) => Self::Slow,
            }
        }
    }

    pub fn role(self) -> Role {
        match self {
            Self::Fast => Role::Success,
            Self::Medium => Role::Warning,
            Self::Slow => Role::Slow,
            Self::Failed => Role::Danger,
            Self::Untested => Role::TextFaint,
            Self::Testing => Role::Accent,
        }
    }
}

/// Format latency per DESIGN.md §3.3: `< 1000` -> `NNN ms`, `>= 1000` -> `N.N s`.
pub fn format_latency(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.1} s", ms as f64 / 1000.0)
    }
}

/// Styled latency token with semantic tier color and glyph.
pub fn latency_span(
    ms: Option<u64>,
    failed: bool,
    testing: bool,
    spinner: &str,
) -> Span<'static> {
    let g = tokens::glyphs();
    let tier = LatencyTier::from_ms(ms, failed, testing);
    let text = match tier {
        LatencyTier::Testing => {
            if spinner.is_empty() {
                g.ellipsis.to_owned()
            } else {
                spinner.to_owned()
            }
        }
        LatencyTier::Failed => g.fail.to_owned(),
        LatencyTier::Untested => g.dash.to_owned(),
        LatencyTier::Fast | LatencyTier::Medium | LatencyTier::Slow => {
            format_latency(ms.unwrap_or(0))
        }
    };
    Span::styled(text, tokens::fg(tier.role()))
}

/// Styled status dot (`●`, `○`, `◐`, `✗`) paired with semantic tone.
pub fn status_dot(state: &str) -> (&'static str, Role) {
    let g = tokens::glyphs();
    if state == "Running" {
        (g.running, Role::Success)
    } else if state == "Starting" || state == "Stopping" {
        (g.starting, Role::Warning)
    } else if state == "Unresponsive" || state.starts_with("Exited") || state.starts_with("Failed")
    {
        (g.fail, Role::Danger)
    } else {
        (g.stopped, Role::TextFaint)
    }
}

pub fn status_dot_span(state: &str) -> Span<'static> {
    let (glyph, role) = status_dot(state);
    Span::styled(glyph.to_owned(), tokens::fg(role))
}

/// Plain colored protocol token per DESIGN.md §3.4 (no bracket clutter).
pub fn protocol_badge(protocol: &str) -> Span<'static> {
    let (label, role) = tokens::protocol_token(protocol);
    Span::styled(label.to_owned(), tokens::fg(role))
}

/// Inline status badge (` text ` on tone background with contrast-safe foreground).
pub fn badge(text: &str, tone: Tone) -> Span<'static> {
    let pal = tokens::active();
    let bg_role = tone.role();
    let fg_role = tokens::ActivePalette::on_tone_role(bg_role);
    Span::styled(
        format!(" {text} "),
        pal.style(fg_role, bg_role).add_modifier(Modifier::BOLD),
    )
}

/// Toggle/filter chip (`[ LABEL ]` or highlighted inline chip).
pub fn chip(text: &str, active: bool) -> Span<'static> {
    let style = if active {
        tokens::fg(Role::Accent).add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        tokens::fg(Role::TextMuted)
    };
    Span::styled(format!(" {text} "), style)
}

/// Solid toggle badge (`SYS`, `TUN`, `LAN` in header).
pub fn toggle_indicator(label: &str, on: bool) -> Span<'static> {
    let style = if on {
        tokens::fg(Role::Accent).add_modifier(Modifier::BOLD)
    } else {
        tokens::fg(Role::TextFaint)
    };
    Span::styled(label.to_owned(), style)
}

/// Format byte sizes per DESIGN.md §3.6 (`1.2 MB` or compact `1.2M`).
pub fn format_bytes(bytes: u64, compact: bool) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        if compact {
            format!("{:.1}T", b / TIB)
        } else {
            format!("{:.2} TB", b / TIB)
        }
    } else if b >= GIB {
        if compact {
            if b >= 100.0 * GIB {
                format!("{:.0}G", b / GIB)
            } else {
                format!("{:.1}G", b / GIB)
            }
        } else {
            format!("{:.2} GB", b / GIB)
        }
    } else if b >= MIB {
        if compact {
            if b >= 100.0 * MIB {
                format!("{:.0}M", b / MIB)
            } else {
                format!("{:.1}M", b / MIB)
            }
        } else {
            format!("{:.1} MB", b / MIB)
        }
    } else if b >= KIB {
        if compact {
            format!("{:.0}K", b / KIB)
        } else {
            format!("{:.1} KB", b / KIB)
        }
    } else if compact {
        format!("{bytes}B")
    } else {
        format!("{bytes} B")
    }
}

/// Format transfer rate per DESIGN.md §3.6 (`8.4 MB/s` or compact `8.4M/s`).
pub fn format_rate(bytes_per_sec: u64, compact: bool) -> String {
    format!("{}/s", format_bytes(bytes_per_sec, compact))
}

/// Format integer count with thin-space grouping (`9 812`) per DESIGN.md §3.6.
pub fn format_count(n: u64) -> String {
    let raw = n.to_string();
    if raw.len() <= 3 {
        return raw;
    }
    let mut out = String::with_capacity(raw.len() + raw.len() / 3);
    for (i, ch) in raw.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

/// Format durations per DESIGN.md §3.6 (`2h 14m`, `14m 03s`, `42s`).
pub fn format_duration(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    let rem = secs % 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins:02}m")
    } else if mins > 0 {
        format!("{mins}m {rem:02}s")
    } else {
        format!("{rem}s")
    }
}

/// Semantic style for a key-value pair's label.
pub fn kv_line(label: &str, value: Vec<Span<'static>>, label_width: usize) -> ratatui::text::Line<'static> {
    let padded = if !label.is_empty() && !value.is_empty() && crate::kit::text::width(label) >= label_width {
        format!("{label} ")
    } else {
        crate::kit::text::pad_cells(label, label_width)
    };
    let mut spans = Vec::with_capacity(value.len() + 1);
    spans.push(Span::styled(padded, tokens::fg(Role::TextMuted)));
    spans.extend(value);
    ratatui::text::Line::from(spans)
}

/// Tone icon + styled message helper.
pub fn tone_style(tone: Tone) -> Style {
    tokens::fg(tone.role())
}
