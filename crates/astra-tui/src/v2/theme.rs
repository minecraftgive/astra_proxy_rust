//! Clean dark and monochrome terminal palette, semantic styles, and display formatting.
use ratatui::{
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, BorderType, Borders},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeMode {
    #[default]
    Dark,
    Mono,
}

impl ThemeMode {
    /// Detect `NO_COLOR` / `ASTRA_NO_COLOR` environment variables.
    pub fn from_env() -> Self {
        let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        let astra_no_color = std::env::var("ASTRA_NO_COLOR")
            .is_ok_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"));
        if no_color || astra_no_color {
            Self::Mono
        } else {
            Self::Dark
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Mono,
            Self::Mono => Self::Dark,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme {
    pub mode: ThemeMode,
    pub bg: Color,
    pub surface: Color,
    pub surface_alt: Color,
    pub border: Color,
    pub border_focus: Color,
    pub text: Color,
    pub muted: Color,
    pub accent: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub info: Color,
    pub selection: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self::new(ThemeMode::Dark)
    }
}

impl Theme {
    pub fn new(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self {
                mode,
                bg: Color::Rgb(15, 18, 25),
                surface: Color::Rgb(22, 27, 37),
                surface_alt: Color::Rgb(30, 36, 49),
                border: Color::Rgb(54, 65, 86),
                border_focus: Color::Rgb(56, 189, 248),
                text: Color::Rgb(226, 232, 240),
                muted: Color::Rgb(148, 163, 184),
                accent: Color::Rgb(56, 189, 248),
                success: Color::Rgb(52, 211, 153),
                warning: Color::Rgb(251, 191, 36),
                danger: Color::Rgb(248, 113, 113),
                info: Color::Rgb(129, 140, 248),
                selection: Color::Rgb(37, 56, 84),
            },
            ThemeMode::Mono => Self {
                mode,
                bg: Color::Reset,
                surface: Color::Reset,
                surface_alt: Color::Reset,
                border: Color::Reset,
                border_focus: Color::Reset,
                text: Color::Reset,
                muted: Color::Reset,
                accent: Color::Reset,
                success: Color::Reset,
                warning: Color::Reset,
                danger: Color::Reset,
                info: Color::Reset,
                selection: Color::Reset,
            },
        }
    }

    pub fn from_env() -> Self {
        Self::new(ThemeMode::from_env())
    }

    pub fn is_mono(&self) -> bool {
        self.mode == ThemeMode::Mono
    }

    pub fn toggle(&mut self) {
        *self = Self::new(self.mode.toggle());
    }

    pub fn bg_style(&self) -> Style {
        Style::default().fg(self.text).bg(self.bg)
    }

    pub fn surface_style(&self) -> Style {
        Style::default().fg(self.text).bg(self.surface)
    }

    pub fn surface_alt_style(&self) -> Style {
        Style::default().fg(self.text).bg(self.surface_alt)
    }

    pub fn border_style(&self, focused: bool) -> Style {
        if self.is_mono() {
            if focused {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default().add_modifier(Modifier::DIM)
            }
        } else {
            Style::default().fg(if focused {
                self.border_focus
            } else {
                self.border
            })
        }
    }

    pub fn title_style(&self, focused: bool) -> Style {
        let base = if self.is_mono() {
            Style::default()
        } else {
            Style::default().fg(if focused { self.accent } else { self.text })
        };
        base.add_modifier(Modifier::BOLD)
    }

    pub fn text_style(&self) -> Style {
        Style::default().fg(self.text)
    }

    pub fn muted_style(&self) -> Style {
        if self.is_mono() {
            Style::default().add_modifier(Modifier::DIM)
        } else {
            Style::default().fg(self.muted)
        }
    }

    pub fn accent_style(&self) -> Style {
        if self.is_mono() {
            Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::default().fg(self.accent).add_modifier(Modifier::BOLD)
        }
    }

    pub fn success_style(&self) -> Style {
        if self.is_mono() {
            Style::default().add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(self.success)
        }
    }

    pub fn warning_style(&self) -> Style {
        if self.is_mono() {
            Style::default().add_modifier(Modifier::UNDERLINED)
        } else {
            Style::default().fg(self.warning)
        }
    }

    pub fn danger_style(&self) -> Style {
        if self.is_mono() {
            Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            Style::default().fg(self.danger)
        }
    }

    pub fn info_style(&self) -> Style {
        if self.is_mono() {
            Style::default()
        } else {
            Style::default().fg(self.info)
        }
    }

    pub fn selection_style(&self) -> Style {
        if self.is_mono() {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default()
                .bg(self.selection)
                .fg(self.text)
                .add_modifier(Modifier::BOLD)
        }
    }

    pub fn badge_running(&self) -> Style {
        if self.is_mono() {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default()
                .fg(self.bg)
                .bg(self.success)
                .add_modifier(Modifier::BOLD)
        }
    }

    pub fn badge_stopped(&self) -> Style {
        if self.is_mono() {
            Style::default().add_modifier(Modifier::DIM)
        } else {
            Style::default().fg(self.muted).bg(self.surface_alt)
        }
    }

    pub fn pill_style(&self, active: bool) -> Style {
        if active {
            if self.is_mono() {
                Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
            } else {
                Style::default()
                    .fg(self.bg)
                    .bg(self.accent)
                    .add_modifier(Modifier::BOLD)
            }
        } else if self.is_mono() {
            Style::default().add_modifier(Modifier::DIM)
        } else {
            Style::default().fg(self.muted).bg(self.surface_alt)
        }
    }

    pub fn latency_style(&self, delay_ms: Option<u64>, alive: Option<bool>) -> Style {
        if alive == Some(false) {
            return self.danger_style();
        }
        match delay_ms {
            Some(ms) if ms <= 150 => self.success_style(),
            Some(ms) if ms <= 400 => self.warning_style(),
            Some(_) => self.danger_style(),
            None => self.muted_style(),
        }
    }

    pub fn panel_block<'a>(&self, title: impl Into<Line<'a>>, focused: bool) -> Block<'a> {
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(self.border_style(focused))
            .style(self.surface_style())
            .title(title.into().style(self.title_style(focused)))
    }
}

/// Terminal column width of `s` using Unicode display widths.
pub fn display_width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// Truncate `s` cleanly on grapheme boundaries so display width never exceeds `max_cols`.
pub fn truncate_display(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if display_width(s) <= max_cols {
        return s.to_owned();
    }
    if max_cols == 1 {
        let mut first = String::new();
        for g in s.graphemes(true) {
            if display_width(g) <= 1 {
                first.push_str(g);
                break;
            }
            return "…".into();
        }
        return if first.is_empty() { "…".into() } else { "…".into() };
    }
    let budget = max_cols.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0;
    for g in s.graphemes(true) {
        let w = display_width(g);
        if used + w > budget {
            break;
        }
        out.push_str(g);
        used += w;
    }
    out.push('…');
    out
}

/// Truncate or right-pad `s` with spaces so its terminal column width equals `cols`.
pub fn pad_display(s: &str, cols: usize) -> String {
    let mut out = truncate_display(s, cols);
    let w = display_width(&out);
    if w < cols {
        out.push_str(&" ".repeat(cols - w));
    }
    out
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut idx = 0;
    while value >= 1024.0 && idx + 1 < UNITS.len() {
        value /= 1024.0;
        idx += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[idx])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[idx])
    } else {
        format!("{value:.2} {}", UNITS[idx])
    }
}

pub fn format_rate(bps: u64) -> String {
    const UNITS: [&str; 5] = ["B/s", "KiB/s", "MiB/s", "GiB/s", "TiB/s"];
    if bps < 1024 {
        return format!("{bps} B/s");
    }
    let mut value = bps as f64;
    let mut idx = 0;
    while value >= 1024.0 && idx + 1 < UNITS.len() {
        value /= 1024.0;
        idx += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[idx])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[idx])
    } else {
        format!("{value:.2} {}", UNITS[idx])
    }
}

pub fn format_duration(secs: u64) -> String {
    if secs < 60 {
        return format!("{secs}s");
    }
    let mins = secs / 60;
    let rem_secs = secs % 60;
    if mins < 60 {
        return format!("{mins}m {rem_secs:02}s");
    }
    let hours = mins / 60;
    let rem_mins = mins % 60;
    if hours < 24 {
        return format!("{hours}h {rem_mins:02}m");
    }
    let days = hours / 24;
    let rem_hours = hours % 24;
    format!("{days}d {rem_hours:02}h")
}
