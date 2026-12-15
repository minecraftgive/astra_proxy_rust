//! Shared semantic design tokens, theme presets, color depth resolution, and glyph sets.
//!
//! All concrete colors (`Color::Rgb`, `Color::Indexed`, named ANSI-16 colors) live ONLY in
//! this module. Components and pages reference semantic [`Role`] values via [`fg`], [`bg`],
//! [`style`], and [`active`].
use crate::client::preferences::{Accent, ColorDepth, Density, Preferences, ThemeId};
use ratatui::style::{Color, Modifier, Style};
use std::cell::Cell;

/// Terminal color capability tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    TrueColor,
    Ansi256,
    Ansi16,
    Monochrome,
}

/// Resolved layout density for the current frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedDensity {
    Compact,
    Comfortable,
}

impl ResolvedDensity {
    pub fn resolve(pref: Density, columns: u16) -> Self {
        match pref {
            Density::Compact => Self::Compact,
            Density::Comfortable => Self::Comfortable,
            Density::Auto => {
                if columns < 120 {
                    Self::Compact
                } else {
                    Self::Comfortable
                }
            }
        }
    }

    pub fn is_comfortable(self) -> bool {
        self == Self::Comfortable
    }
}

/// Semantic color roles from DESIGN.md §3.1 and §3.4.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Canvas,
    Surface,
    Raised,
    Sunken,
    Line,
    Text,
    TextMuted,
    TextFaint,
    Accent,
    AccentBg,
    OnAccent,
    OnToneDark,
    SelSubtle,
    Success,
    Warning,
    Danger,
    Info,
    Upload,
    Download,
    Slow,
    Match,
    ProtoSs,
    ProtoVmess,
    ProtoVless,
    ProtoTrojan,
    ProtoHy2,
    ProtoTuic,
    ProtoSocks,
    ProtoHttp,
}

/// Complete resolved color palette for one frame (zero raw RGB lookups during rendering).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActivePalette {
    pub theme: ThemeId,
    pub accent_id: Accent,
    pub depth: Depth,
    pub is_dark: bool,
    pub high_contrast: bool,
    pub transparent_bg: bool,
    pub density: ResolvedDensity,
    pub unicode: bool,
    pub canvas: Color,
    pub surface: Color,
    pub raised: Color,
    pub sunken: Color,
    pub line: Color,
    pub text: Color,
    pub text_muted: Color,
    pub text_faint: Color,
    pub accent: Color,
    pub accent_bg: Color,
    pub on_accent: Color,
    pub on_tone_dark: Color,
    pub sel_subtle: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub info: Color,
    pub upload: Color,
    pub download: Color,
    pub slow: Color,
    pub match_bg: Color,
    pub proto_ss: Color,
    pub proto_vmess: Color,
    pub proto_vless: Color,
    pub proto_trojan: Color,
    pub proto_hy2: Color,
    pub proto_tuic: Color,
    pub proto_socks: Color,
    pub proto_http: Color,
}

impl Default for ActivePalette {
    fn default() -> Self {
        resolve_palette(
            ThemeId::Dark,
            Accent::Indigo,
            Depth::TrueColor,
            true,
            ResolvedDensity::Compact,
            true,
        )
    }
}

impl ActivePalette {
    pub fn color(&self, role: Role) -> Color {
        match role {
            Role::Canvas => self.canvas,
            Role::Surface => self.surface,
            Role::Raised => self.raised,
            Role::Sunken => self.sunken,
            Role::Line => self.line,
            Role::Text => self.text,
            Role::TextMuted => self.text_muted,
            Role::TextFaint => self.text_faint,
            Role::Accent => self.accent,
            Role::AccentBg => self.accent_bg,
            Role::OnAccent => self.on_accent,
            Role::OnToneDark => self.on_tone_dark,
            Role::SelSubtle => self.sel_subtle,
            Role::Success => self.success,
            Role::Warning => self.warning,
            Role::Danger => self.danger,
            Role::Info => self.info,
            Role::Upload => self.upload,
            Role::Download => self.download,
            Role::Slow => self.slow,
            Role::Match => self.match_bg,
            Role::ProtoSs => self.proto_ss,
            Role::ProtoVmess => self.proto_vmess,
            Role::ProtoVless => self.proto_vless,
            Role::ProtoTrojan => self.proto_trojan,
            Role::ProtoHy2 => self.proto_hy2,
            Role::ProtoTuic => self.proto_tuic,
            Role::ProtoSocks => self.proto_socks,
            Role::ProtoHttp => self.proto_http,
        }
    }

    pub fn fg(&self, role: Role) -> Style {
        if self.depth == Depth::Monochrome {
            let mut st = Style::default();
            match role {
                Role::TextMuted | Role::TextFaint | Role::Line => {
                    st = st.add_modifier(Modifier::DIM);
                }
                Role::Accent | Role::Warning | Role::Danger | Role::Slow => {
                    st = st.add_modifier(Modifier::BOLD);
                }
                _ => {}
            }
            return st;
        }
        let color = self.color(role);
        if color == Color::Reset {
            Style::default()
        } else {
            Style::default().fg(color)
        }
    }

    pub fn bg(&self, role: Role) -> Style {
        if self.depth == Depth::Monochrome {
            return match role {
                Role::Canvas | Role::Surface | Role::Sunken => Style::default(),
                Role::Match => Style::default().add_modifier(Modifier::REVERSED | Modifier::UNDERLINED),
                Role::SelSubtle => Style::default().add_modifier(Modifier::UNDERLINED),
                _ => Style::default().add_modifier(Modifier::REVERSED),
            };
        }
        let color = self.color(role);
        if color == Color::Reset {
            Style::default()
        } else {
            Style::default().bg(color)
        }
    }

    pub fn style(&self, fg_role: Role, bg_role: Role) -> Style {
        if self.depth == Depth::Monochrome {
            let base = self.bg(bg_role);
            let fg_st = self.fg(fg_role);
            return base.add_modifier(fg_st.add_modifier);
        }
        let mut st = Style::default();
        let fc = self.color(fg_role);
        if fc != Color::Reset {
            st = st.fg(fc);
        }
        let bc = self.color(bg_role);
        if bc != Color::Reset {
            st = st.bg(bc);
        }
        st
    }

    /// Foreground role for readable text placed directly on top of a tone background.
    pub fn on_tone_role(tone: Role) -> Role {
        match tone {
            Role::AccentBg | Role::Danger => Role::OnAccent,
            _ => Role::OnToneDark,
        }
    }

    /// Surface background for non-transparent themes (returns `Style::default()` if transparent/16/mono).
    pub fn canvas_style(&self) -> Style {
        let mut st = Style::default();
        if self.text != Color::Reset {
            st = st.fg(self.text);
        }
        if self.canvas != Color::Reset {
            st = st.bg(self.canvas);
        }
        st
    }

    pub fn has_canvas_bg(&self) -> bool {
        self.canvas != Color::Reset
    }

    pub fn has_surface_bg(&self) -> bool {
        self.surface != Color::Reset
    }

    pub fn raised_style(&self) -> Style {
        let mut st = Style::default();
        if self.text != Color::Reset {
            st = st.fg(self.text);
        }
        if self.raised != Color::Reset {
            st = st.bg(self.raised);
        }
        st
    }

    pub fn sunken_style(&self) -> Style {
        let mut st = Style::default();
        if self.text != Color::Reset {
            st = st.fg(self.text);
        }
        if self.sunken != Color::Reset {
            st = st.bg(self.sunken);
        }
        st
    }

    pub fn glyphs(&self) -> Glyphs {
        if self.unicode {
            Glyphs::UNICODE
        } else {
            Glyphs::ASCII
        }
    }
}

/// Safe terminal glyph set with ASCII fallback for non-UTF-8 / `TERM=linux` consoles (DESIGN.md §3.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glyphs {
    pub running: &'static str,
    pub stopped: &'static str,
    pub starting: &'static str,
    pub ok: &'static str,
    pub fail: &'static str,
    pub warn: &'static str,
    pub ellipsis: &'static str,
    pub dash: &'static str,
    pub chevron_r: &'static str,
    pub active_mark: &'static str,
    pub chevron_d: &'static str,
    pub up: &'static str,
    pub down: &'static str,
    pub conns: &'static str,
    pub paused: &'static str,
    pub star: &'static str,
    pub brand: &'static str,
    pub vbar: &'static str,
    pub hbar: &'static str,
    pub tl: &'static str,
    pub tr: &'static str,
    pub bl: &'static str,
    pub br: &'static str,
    pub radio_on: &'static str,
    pub radio_off: &'static str,
    pub changed: &'static str,
    pub spark: [&'static str; 8],
}

impl Glyphs {
    pub const UNICODE: Self = Self {
        running: "●",
        stopped: "○",
        starting: "◐",
        ok: "✓",
        fail: "✗",
        warn: "!",
        ellipsis: "…",
        dash: "—",
        chevron_r: "›",
        active_mark: "▸",
        chevron_d: "▾",
        up: "↑",
        down: "↓",
        conns: "⇄",
        paused: "⏸",
        star: "★",
        brand: "◆",
        vbar: "│",
        hbar: "─",
        tl: "╭",
        tr: "╮",
        bl: "╰",
        br: "╯",
        radio_on: "◉",
        radio_off: "○",
        changed: "◆",
        spark: ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"],
    };

    pub const ASCII: Self = Self {
        running: "*",
        stopped: "o",
        starting: "~",
        ok: "v",
        fail: "x",
        warn: "!",
        ellipsis: "...",
        dash: "-",
        chevron_r: ">",
        active_mark: ">",
        chevron_d: "v",
        up: "^",
        down: "v",
        conns: "<>",
        paused: "||",
        star: "*",
        brand: "#",
        vbar: "|",
        hbar: "-",
        tl: "+",
        tr: "+",
        bl: "+",
        br: "+",
        radio_on: "*",
        radio_off: "o",
        changed: "*",
        spark: ["_", "_", ".", ".", "-", "=", "=", "#"],
    };
}

/// Detect whether the current terminal supports UTF-8 glyphs.
pub fn detect_unicode() -> bool {
    if cfg!(test) {
        return true;
    }
    if std::env::var("TERM")
        .ok()
        .is_some_and(|t| t.eq_ignore_ascii_case("linux") || t.eq_ignore_ascii_case("dumb"))
    {
        return false;
    }
    let locale = std::env::var("LC_ALL")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("LC_CTYPE").ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("LANG").ok().filter(|s| !s.is_empty()));
    match locale {
        Some(loc) => {
            let lower = loc.to_ascii_lowercase();
            lower.contains("utf-8") || lower.contains("utf8")
        }
        None => cfg!(target_os = "macos") || cfg!(windows),
    }
}

/// Detect whether the terminal prefers a light background (falls back to dark).
/// Honors `COLORFGBG` (common in iTerm2/rxvt/Konsole) without blocking on terminal I/O.
pub fn detect_terminal_dark() -> bool {
    if cfg!(test) {
        return true;
    }
    if let Ok(val) = std::env::var("COLORFGBG") {
        if let Some(bg_str) = val.rsplit(';').next() {
            if let Ok(bg) = bg_str.trim().parse::<u8>() {
                // Standard ANSI background indices 7 (light gray) or 15 (white) indicate light terminal.
                return !(bg == 7 || bg == 15);
            }
        }
    }
    true
}

/// Resolve `ColorDepth` preference against detected terminal color count and `NO_COLOR`.
pub fn resolve_depth(pref: ColorDepth, detected: Option<u16>) -> Depth {
    let auto_depth = match detected {
        None | Some(0..=1) => Depth::Monochrome,
        Some(2..=255) => Depth::Ansi16,
        Some(256..=65534) => Depth::Ansi256,
        Some(u16::MAX) => Depth::TrueColor,
    };
    if auto_depth == Depth::Monochrome && detected.is_none() {
        // NO_COLOR forces monochrome per DESIGN.md §6.
        return Depth::Monochrome;
    }
    match pref {
        ColorDepth::Auto => auto_depth,
        ColorDepth::TrueColor => Depth::TrueColor,
        ColorDepth::Ansi256 => Depth::Ansi256,
        ColorDepth::Ansi16 => Depth::Ansi16,
        ColorDepth::Monochrome => Depth::Monochrome,
    }
}

#[derive(Clone, Copy)]
struct Rgb(u8, u8, u8);

impl Rgb {
    const fn to_color(self) -> Color {
        Color::Rgb(self.0, self.1, self.2)
    }

    fn mix_white(self, t: f32) -> Self {
        let m = |c: u8| ((c as f32) + (255.0 - c as f32) * t).round().clamp(0.0, 255.0) as u8;
        Self(m(self.0), m(self.1), m(self.2))
    }

    fn to_ansi256(self) -> Color {
        const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
        let near = |v: u8| {
            (0..6)
                .min_by_key(|&i| (v as i32 - LEVELS[i] as i32).abs())
                .unwrap()
        };
        let (ri, gi, bi) = (near(self.0), near(self.1), near(self.2));
        let gray = (((self.0 as i32 + self.1 as i32 + self.2 as i32) / 3 - 8 + 5) / 10)
            .clamp(0, 23) as u8;
        let lv = 8 + gray * 10;
        let dist = |a: (u8, u8, u8), b: (u8, u8, u8)| {
            (a.0 as i32 - b.0 as i32).pow(2)
                + (a.1 as i32 - b.1 as i32).pow(2)
                + (a.2 as i32 - b.2 as i32).pow(2)
        };
        let rgb = (self.0, self.1, self.2);
        if dist(rgb, (lv, lv, lv)) < dist(rgb, (LEVELS[ri], LEVELS[gi], LEVELS[bi])) {
            Color::Indexed(232 + gray)
        } else {
            Color::Indexed((16 + 36 * ri + 6 * gi + bi) as u8)
        }
    }
}

struct ThemeRgb {
    is_dark: bool,
    high_contrast: bool,
    nord_accent: bool,
    canvas: Rgb,
    surface: Rgb,
    raised: Rgb,
    sunken: Rgb,
    line: Rgb,
    text: Rgb,
    text_muted: Rgb,
    text_faint: Rgb,
    on_accent: Rgb,
    sel_subtle: Rgb,
    success: Rgb,
    warning: Rgb,
    danger: Rgb,
    info: Rgb,
    upload: Rgb,
    download: Rgb,
    slow: Rgb,
    match_bg: Rgb,
}

const DARK_BASE: ThemeRgb = ThemeRgb {
    is_dark: true,
    high_contrast: false,
    nord_accent: false,
    canvas: Rgb(0x0F, 0x12, 0x17),
    surface: Rgb(0x16, 0x1B, 0x22),
    raised: Rgb(0x1E, 0x24, 0x2D),
    sunken: Rgb(0x0B, 0x0E, 0x12),
    line: Rgb(0x2B, 0x32, 0x3D),
    text: Rgb(0xE6, 0xE9, 0xEF),
    text_muted: Rgb(0x96, 0x9D, 0xAA),
    text_faint: Rgb(0x5E, 0x66, 0x74),
    on_accent: Rgb(0xFF, 0xFF, 0xFF),
    sel_subtle: Rgb(0x22, 0x29, 0x37),
    success: Rgb(0x4A, 0xCB, 0x86),
    warning: Rgb(0xE9, 0xB9, 0x49),
    danger: Rgb(0xF2, 0x6B, 0x6B),
    info: Rgb(0x5A, 0xB4, 0xF5),
    upload: Rgb(0xC7, 0x92, 0xEA),
    download: Rgb(0x4D, 0xD0, 0xE1),
    slow: Rgb(0xF0, 0x88, 0x3E),
    match_bg: Rgb(0xE9, 0xB9, 0x49),
};

const LIGHT_BASE: ThemeRgb = ThemeRgb {
    is_dark: false,
    high_contrast: false,
    nord_accent: false,
    canvas: Rgb(0xF6, 0xF7, 0xF9),
    surface: Rgb(0xFF, 0xFF, 0xFF),
    raised: Rgb(0xFF, 0xFF, 0xFF),
    sunken: Rgb(0xEE, 0xF0, 0xF3),
    line: Rgb(0xDD, 0xE1, 0xE6),
    text: Rgb(0x1B, 0x1F, 0x24),
    text_muted: Rgb(0x5F, 0x66, 0x72),
    text_faint: Rgb(0x9A, 0xA0, 0xAA),
    on_accent: Rgb(0xFF, 0xFF, 0xFF),
    sel_subtle: Rgb(0xE8, 0xEB, 0xFA),
    success: Rgb(0x1A, 0x8F, 0x4E),
    warning: Rgb(0xA8, 0x6A, 0x00),
    danger: Rgb(0xCC, 0x33, 0x33),
    info: Rgb(0x1F, 0x7B, 0xC1),
    upload: Rgb(0x8E, 0x44, 0xC4),
    download: Rgb(0x00, 0x83, 0x8F),
    slow: Rgb(0xC2, 0x5E, 0x00),
    match_bg: Rgb(0xFF, 0xE0, 0x8A),
};

fn theme_rgb(theme: ThemeId) -> ThemeRgb {
    let resolved = match theme {
        ThemeId::Auto => {
            if detect_terminal_dark() {
                ThemeId::Dark
            } else {
                ThemeId::Light
            }
        }
        other => other,
    };
    match resolved {
        ThemeId::Dark | ThemeId::Auto => DARK_BASE,
        ThemeId::Light => LIGHT_BASE,
        ThemeId::Midnight => ThemeRgb {
            canvas: Rgb(0x00, 0x00, 0x00),
            surface: Rgb(0x0A, 0x0C, 0x10),
            raised: Rgb(0x14, 0x17, 0x1C),
            sunken: Rgb(0x00, 0x00, 0x00),
            line: Rgb(0x22, 0x27, 0x2F),
            ..DARK_BASE
        },
        ThemeId::Contrast => ThemeRgb {
            high_contrast: true,
            canvas: Rgb(0x00, 0x00, 0x00),
            surface: Rgb(0x00, 0x00, 0x00),
            raised: Rgb(0x0C, 0x0C, 0x0C),
            sunken: Rgb(0x00, 0x00, 0x00),
            line: Rgb(0x9A, 0xA3, 0xB2),
            text: Rgb(0xFF, 0xFF, 0xFF),
            text_muted: Rgb(0xD0, 0xD5, 0xDD),
            text_faint: Rgb(0xA9, 0xB0, 0xBC),
            sel_subtle: Rgb(0x2A, 0x2F, 0x3A),
            ..DARK_BASE
        },
        ThemeId::ContrastLight => ThemeRgb {
            high_contrast: true,
            canvas: Rgb(0xFF, 0xFF, 0xFF),
            surface: Rgb(0xFF, 0xFF, 0xFF),
            raised: Rgb(0xFF, 0xFF, 0xFF),
            line: Rgb(0x5B, 0x62, 0x70),
            text: Rgb(0x00, 0x00, 0x00),
            text_muted: Rgb(0x30, 0x35, 0x3D),
            text_faint: Rgb(0x55, 0x5B, 0x66),
            ..LIGHT_BASE
        },
        ThemeId::Nord => ThemeRgb {
            nord_accent: true,
            canvas: Rgb(0x2E, 0x34, 0x40),
            surface: Rgb(0x3B, 0x42, 0x52),
            raised: Rgb(0x43, 0x4C, 0x5E),
            sunken: Rgb(0x2B, 0x30, 0x3B),
            line: Rgb(0x4C, 0x56, 0x6A),
            text: Rgb(0xEC, 0xEF, 0xF4),
            text_muted: Rgb(0xAE, 0xB7, 0xC6),
            text_faint: Rgb(0x7B, 0x86, 0x9A),
            sel_subtle: Rgb(0x43, 0x4C, 0x5E),
            success: Rgb(0xA3, 0xBE, 0x8C),
            warning: Rgb(0xEB, 0xCB, 0x8B),
            danger: Rgb(0xBF, 0x61, 0x6A),
            info: Rgb(0x88, 0xC0, 0xD0),
            ..DARK_BASE
        },
    }
}

struct AccentSpec {
    bg: Rgb,
    dark: Rgb,
    light: Rgb,
    ansi256_bg: u8,
    ansi16_fg_dark: Color,
    ansi16_fg_light: Color,
    ansi16_bg: Color,
}

fn accent_spec(accent: Accent) -> AccentSpec {
    match accent {
        Accent::Indigo => AccentSpec {
            bg: Rgb(0x55, 0x62, 0xE8),
            dark: Rgb(0x8C, 0x96, 0xFF),
            light: Rgb(0x43, 0x52, 0xD0),
            ansi256_bg: 62,
            ansi16_fg_dark: Color::LightBlue,
            ansi16_fg_light: Color::Blue,
            ansi16_bg: Color::Blue,
        },
        Accent::Teal => AccentSpec {
            bg: Rgb(0x0F, 0x9F, 0x9A),
            dark: Rgb(0x4F, 0xD1, 0xC5),
            light: Rgb(0x0B, 0x7F, 0x7B),
            ansi256_bg: 37,
            ansi16_fg_dark: Color::LightCyan,
            ansi16_fg_light: Color::Cyan,
            ansi16_bg: Color::Cyan,
        },
        Accent::Green => AccentSpec {
            bg: Rgb(0x2E, 0x9F, 0x5B),
            dark: Rgb(0x5F, 0xD3, 0x8D),
            light: Rgb(0x1F, 0x7F, 0x45),
            ansi256_bg: 35,
            ansi16_fg_dark: Color::LightGreen,
            ansi16_fg_light: Color::Green,
            ansi16_bg: Color::Green,
        },
        Accent::Violet => AccentSpec {
            bg: Rgb(0x8B, 0x5C, 0xF6),
            dark: Rgb(0xB6, 0x9C, 0xFF),
            light: Rgb(0x6D, 0x3F, 0xD8),
            ansi256_bg: 99,
            ansi16_fg_dark: Color::LightMagenta,
            ansi16_fg_light: Color::Magenta,
            ansi16_bg: Color::Magenta,
        },
        Accent::Rose => AccentSpec {
            bg: Rgb(0xE5, 0x48, 0x6F),
            dark: Rgb(0xFF, 0x8F, 0xA8),
            light: Rgb(0xC4, 0x2F, 0x55),
            ansi256_bg: 168,
            ansi16_fg_dark: Color::LightRed,
            ansi16_fg_light: Color::Red,
            ansi16_bg: Color::Red,
        },
        Accent::Amber => AccentSpec {
            bg: Rgb(0xC9, 0x85, 0x12),
            dark: Rgb(0xF2, 0xC0, 0x65),
            light: Rgb(0x9A, 0x62, 0x00),
            ansi256_bg: 172,
            ansi16_fg_dark: Color::LightYellow,
            ansi16_fg_light: Color::Yellow,
            ansi16_bg: Color::Yellow,
        },
    }
}

/// Resolve a full [`ActivePalette`] from preferences, color depth, and frame width.
pub fn resolve(prefs: &Preferences, detected_colors: Option<u16>, columns: u16) -> ActivePalette {
    let depth = resolve_depth(prefs.colors, detected_colors);
    let density = ResolvedDensity::resolve(prefs.density, columns);
    resolve_palette(
        prefs.theme,
        prefs.accent,
        depth,
        prefs.transparent_background,
        density,
        detect_unicode(),
    )
}

/// Direct palette builder (also used by tests and snapshots).
pub fn resolve_palette(
    theme: ThemeId,
    accent_id: Accent,
    depth: Depth,
    transparent_bg: bool,
    density: ResolvedDensity,
    unicode: bool,
) -> ActivePalette {
    let t = theme_rgb(theme);
    let ac = accent_spec(accent_id);
    let mut accent_bg_rgb = ac.bg;
    let mut accent_rgb = if t.is_dark { ac.dark } else { ac.light };
    if t.nord_accent && accent_id == Accent::Indigo {
        accent_bg_rgb = Rgb(0x5E, 0x81, 0xAC);
        accent_rgb = Rgb(0x81, 0xA1, 0xC1);
    }
    if t.high_contrast && t.is_dark {
        accent_rgb = accent_rgb.mix_white(0.25);
    }
    let on_tone_dark_rgb = Rgb(0x11, 0x11, 0x11);
    let proto_ss = if t.is_dark { Rgb(0x4F, 0xD1, 0xC5) } else { Rgb(0x0B, 0x7F, 0x7B) };
    let proto_vmess = if t.is_dark { Rgb(0x5A, 0xB4, 0xF5) } else { Rgb(0x1F, 0x7B, 0xC1) };
    let proto_vless = if t.is_dark { Rgb(0x8C, 0x96, 0xFF) } else { Rgb(0x43, 0x52, 0xD0) };
    let proto_trojan = if t.is_dark { Rgb(0xFF, 0x8F, 0xA8) } else { Rgb(0xC4, 0x2F, 0x55) };
    let proto_hy2 = if t.is_dark { Rgb(0xF2, 0xC0, 0x65) } else { Rgb(0x9A, 0x62, 0x00) };
    let proto_tuic = if t.is_dark { Rgb(0xF0, 0x88, 0x3E) } else { Rgb(0xC2, 0x5E, 0x00) };
    let proto_socks = if t.is_dark { Rgb(0x96, 0x9D, 0xAA) } else { Rgb(0x5F, 0x66, 0x72) };
    let proto_http = proto_socks;

    let map = |rgb: Rgb| -> Color {
        match depth {
            Depth::TrueColor => rgb.to_color(),
            Depth::Ansi256 => rgb.to_ansi256(),
            Depth::Ansi16 | Depth::Monochrome => Color::Reset,
        }
    };

    match depth {
        Depth::Monochrome => ActivePalette {
            theme,
            accent_id,
            depth,
            is_dark: t.is_dark,
            high_contrast: t.high_contrast,
            transparent_bg: true,
            density,
            unicode,
            canvas: Color::Reset,
            surface: Color::Reset,
            raised: Color::Reset,
            sunken: Color::Reset,
            line: Color::Reset,
            text: Color::Reset,
            text_muted: Color::Reset,
            text_faint: Color::Reset,
            accent: Color::Reset,
            accent_bg: Color::Reset,
            on_accent: Color::Reset,
            on_tone_dark: Color::Reset,
            sel_subtle: Color::Reset,
            success: Color::Reset,
            warning: Color::Reset,
            danger: Color::Reset,
            info: Color::Reset,
            upload: Color::Reset,
            download: Color::Reset,
            slow: Color::Reset,
            match_bg: Color::Reset,
            proto_ss: Color::Reset,
            proto_vmess: Color::Reset,
            proto_vless: Color::Reset,
            proto_trojan: Color::Reset,
            proto_hy2: Color::Reset,
            proto_tuic: Color::Reset,
            proto_socks: Color::Reset,
            proto_http: Color::Reset,
        },
        Depth::Ansi16 => ActivePalette {
            theme,
            accent_id,
            depth,
            is_dark: t.is_dark,
            high_contrast: t.high_contrast,
            transparent_bg: true,
            density,
            unicode,
            canvas: Color::Reset,
            surface: Color::Reset,
            raised: if t.is_dark { Color::Black } else { Color::White },
            sunken: Color::Reset,
            line: Color::DarkGray,
            text: Color::Reset,
            text_muted: if t.is_dark { Color::Gray } else { Color::DarkGray },
            text_faint: Color::DarkGray,
            accent: if t.is_dark {
                ac.ansi16_fg_dark
            } else {
                ac.ansi16_fg_light
            },
            accent_bg: ac.ansi16_bg,
            on_accent: Color::White,
            on_tone_dark: Color::Black,
            sel_subtle: Color::DarkGray,
            success: Color::Green,
            warning: Color::Yellow,
            danger: Color::Red,
            info: Color::Cyan,
            upload: Color::Magenta,
            download: Color::Cyan,
            slow: Color::LightRed,
            match_bg: Color::Yellow,
            proto_ss: Color::Cyan,
            proto_vmess: Color::Blue,
            proto_vless: Color::LightBlue,
            proto_trojan: Color::LightRed,
            proto_hy2: Color::Yellow,
            proto_tuic: Color::LightRed,
            proto_socks: Color::Gray,
            proto_http: Color::Gray,
        },
        Depth::TrueColor | Depth::Ansi256 => {
            let hide_bg = transparent_bg;
            let accent_bg = if depth == Depth::Ansi256 && !(t.nord_accent && accent_id == Accent::Indigo) {
                Color::Indexed(ac.ansi256_bg)
            } else {
                map(accent_bg_rgb)
            };
            ActivePalette {
                theme,
                accent_id,
                depth,
                is_dark: t.is_dark,
                high_contrast: t.high_contrast,
                transparent_bg: hide_bg,
                density,
                unicode,
                canvas: if hide_bg { Color::Reset } else { map(t.canvas) },
                surface: if hide_bg { Color::Reset } else { map(t.surface) },
                raised: map(t.raised),
                sunken: map(t.sunken),
                line: map(t.line),
                text: map(t.text),
                text_muted: map(t.text_muted),
                text_faint: map(t.text_faint),
                accent: map(accent_rgb),
                accent_bg,
                on_accent: if depth == Depth::Ansi256 {
                    Color::Indexed(231)
                } else {
                    map(t.on_accent)
                },
                on_tone_dark: if depth == Depth::Ansi256 {
                    Color::Indexed(233)
                } else {
                    map(on_tone_dark_rgb)
                },
                sel_subtle: map(t.sel_subtle),
                success: map(t.success),
                warning: map(t.warning),
                danger: map(t.danger),
                info: map(t.info),
                upload: map(t.upload),
                download: map(t.download),
                slow: map(t.slow),
                match_bg: map(t.match_bg),
                proto_ss: map(proto_ss),
                proto_vmess: map(proto_vmess),
                proto_vless: map(proto_vless),
                proto_trojan: map(proto_trojan),
                proto_hy2: map(proto_hy2),
                proto_tuic: map(proto_tuic),
                proto_socks: map(proto_socks),
                proto_http: map(proto_http),
            }
        }
    }
}

thread_local! {
    static ACTIVE: Cell<ActivePalette> = Cell::new(ActivePalette::default());
}

/// Set the active palette for the current render pass on this thread.
pub fn set_active(palette: ActivePalette) {
    ACTIVE.with(|cell| cell.set(palette));
}

/// Read the active palette for the current render pass.
pub fn active() -> ActivePalette {
    ACTIVE.with(Cell::get)
}

/// Semantic foreground style for `role` using the active palette.
pub fn fg(role: Role) -> Style {
    active().fg(role)
}

/// Semantic background style for `role` using the active palette.
pub fn bg(role: Role) -> Style {
    active().bg(role)
}

/// Semantic combined foreground + background style using the active palette.
pub fn style(fg_role: Role, bg_role: Role) -> Style {
    active().style(fg_role, bg_role)
}

/// Resolved color value for `role` using the active palette.
pub fn color(role: Role) -> Color {
    active().color(role)
}

/// Active glyph set (Unicode or ASCII fallback).
pub fn glyphs() -> Glyphs {
    active().glyphs()
}

/// Whether the current render pass uses comfortable density.
pub fn is_comfortable() -> bool {
    active().density.is_comfortable()
}

/// Post-render safety pass for `Monochrome` / `NO_COLOR` terminals: strips any stray
/// colors while preserving legibility through modifiers.
pub fn degrade_cell_monochrome(
    fg: Color,
    bg: Color,
    modifier: Modifier,
) -> (Color, Color, Modifier) {
    let mut out = modifier;
    if bg != Color::Reset {
        out |= Modifier::REVERSED;
    }
    if fg == Color::DarkGray {
        out |= Modifier::DIM;
    }
    if fg == Color::Red {
        out |= Modifier::BOLD;
    }
    (Color::Reset, Color::Reset, out)
}

/// Convenience helper for mapping a protocol name to `(label, Role)`.
pub fn protocol_token(proto: &str) -> (&'static str, Role) {
    let lower = proto.trim().to_ascii_lowercase();
    if lower.contains("shadowsocks2022") || lower == "ss22" || lower == "ss2022" {
        ("SS22", Role::ProtoSs)
    } else if lower.contains("shadowsocks") || lower == "ss" {
        ("SS", Role::ProtoSs)
    } else if lower.contains("vmess") {
        ("VMESS", Role::ProtoVmess)
    } else if lower.contains("vless") {
        if lower.contains("reality") {
            ("VLESS·R", Role::ProtoVless)
        } else {
            ("VLESS", Role::ProtoVless)
        }
    } else if lower.contains("trojan") {
        ("TROJAN", Role::ProtoTrojan)
    } else if lower.contains("hysteria") || lower == "hy2" {
        ("HY2", Role::ProtoHy2)
    } else if lower.contains("tuic") {
        ("TUIC", Role::ProtoTuic)
    } else if lower.contains("socks") {
        ("SOCKS", Role::ProtoSocks)
    } else if lower.contains("http") {
        ("HTTP", Role::ProtoHttp)
    } else if lower == "direct" {
        ("DIRECT", Role::TextMuted)
    } else if lower == "reject" || lower == "block" {
        ("REJECT", Role::Danger)
    } else if lower == "select"
        || lower == "url-test"
        || lower == "fallback"
        || lower == "load-balance"
        || lower == "relay"
        || lower == "group"
    {
        ("GROUP", Role::Accent)
    } else {
        ("PROXY", Role::TextMuted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_all_themes_and_depths() {
        for theme in ThemeId::ALL {
            for depth in [
                Depth::TrueColor,
                Depth::Ansi256,
                Depth::Ansi16,
                Depth::Monochrome,
            ] {
                let pal = resolve_palette(
                    theme,
                    Accent::Indigo,
                    depth,
                    false,
                    ResolvedDensity::Comfortable,
                    true,
                );
                if depth == Depth::Monochrome {
                    assert_eq!(pal.accent, Color::Reset);
                    assert_eq!(pal.canvas, Color::Reset);
                } else if depth == Depth::Ansi16 {
                    assert_eq!(pal.canvas, Color::Reset);
                    assert_eq!(pal.upload, Color::Magenta);
                    assert_eq!(pal.download, Color::Cyan);
                } else {
                    assert_ne!(pal.accent, Color::Reset);
                    assert_ne!(pal.upload, pal.download);
                }
            }
        }
    }

    #[test]
    fn transparent_background_resets_canvas_and_surface() {
        let trans = resolve_palette(
            ThemeId::Dark,
            Accent::Indigo,
            Depth::TrueColor,
            true,
            ResolvedDensity::Compact,
            true,
        );
        assert_eq!(trans.canvas, Color::Reset);
        assert_eq!(trans.surface, Color::Reset);
        assert_ne!(trans.raised, Color::Reset);

        let opaque = resolve_palette(
            ThemeId::Light,
            Accent::Teal,
            Depth::TrueColor,
            false,
            ResolvedDensity::Comfortable,
            true,
        );
        assert_eq!(opaque.canvas, Color::Rgb(0xF6, 0xF7, 0xF9));
        assert_eq!(opaque.surface, Color::Rgb(0xFF, 0xFF, 0xFF));
    }

    #[test]
    fn nord_default_accent_override() {
        let nord_default = resolve_palette(
            ThemeId::Nord,
            Accent::Indigo,
            Depth::TrueColor,
            false,
            ResolvedDensity::Comfortable,
            true,
        );
        assert_eq!(nord_default.accent, Color::Rgb(0x81, 0xA1, 0xC1));
        assert_eq!(nord_default.accent_bg, Color::Rgb(0x5E, 0x81, 0xAC));
    }
}
