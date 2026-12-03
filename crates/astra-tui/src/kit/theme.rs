//! Shared colors so every screen marks the same things the same way.
use ratatui::style::{Color, Modifier, Style};

pub const BLUE: Color = Color::Rgb(79, 91, 213);
pub const ACCENT: Color = BLUE;
pub const MUTED: Color = Color::Rgb(140, 147, 161);
pub const FAINT: Color = Color::DarkGray;
pub const FOCUS: Color = Color::Cyan;
pub const SUBTLE_BG: Color = Color::Rgb(24, 28, 34);
pub const FRESH_BG: Color = Color::Rgb(10, 36, 32);
pub const FRESH_SELECTED_BG: Color = Color::Rgb(16, 48, 42);
pub const UPLOAD: Color = Color::Magenta;
pub const DOWNLOAD: Color = Color::Cyan;

/// Semantic tone for status indicators, badges, notices and modal borders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Info,
    Success,
    Warning,
    Danger,
    Accent,
}

impl Tone {
    pub fn color(self) -> Color {
        match self {
            Self::Neutral => MUTED,
            Self::Info => Color::Cyan,
            Self::Success => Color::Green,
            Self::Warning => Color::Yellow,
            Self::Danger => Color::Red,
            Self::Accent => BLUE,
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Neutral => "•",
            Self::Info => "•",
            Self::Success => "✓",
            Self::Warning => "!",
            Self::Danger => "✗",
            Self::Accent => "›",
        }
    }
}

/// The row, tab or choice under the cursor; white on blue reads on every background.
pub fn selected() -> Style {
    Style::default().bg(BLUE).fg(Color::White)
}
/// Cursor row whose spans carry meaning in their colors (highlighted values).
/// A neutral background keeps blue proxy labels distinct from the selection.
/// Leave the foreground unset: list highlights are applied after span styles.
pub fn selected_keep_colors() -> Style {
    Style::default().bg(SUBTLE_BG)
}
/// A focused pane's cursor when keyboard focus has moved to a neighbouring pane.
pub fn selected_inactive() -> Style {
    Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
}
/// Text matching the current search or filter.
pub fn matched() -> Style {
    Style::default().bg(Color::Yellow).fg(Color::Black)
}
/// Panel title: bold default foreground when focused, muted otherwise.
pub fn panel_title(focused: bool) -> Style {
    if focused {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(MUTED)
    }
}
/// Panel border: focus highlight when focused, faint otherwise.
pub fn border(focused: bool) -> Style {
    Style::default().fg(if focused { FOCUS } else { FAINT })
}
/// Key cap style in hint lines.
pub fn key() -> Style {
    Style::default().fg(FOCUS).add_modifier(Modifier::BOLD)
}
/// Secondary description text in hint lines and empty states.
pub fn description() -> Style {
    Style::default().fg(MUTED)
}
/// Separator glyph style (`·`, `│`).
pub fn separator() -> Style {
    Style::default().fg(FAINT)
}
/// Field label style.
pub fn label() -> Style {
    Style::default().fg(MUTED)
}
/// Page tab style.
pub fn tab(active: bool) -> Style {
    if active {
        Style::default()
            .bg(BLUE)
            .fg(Color::White)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(MUTED)
    }
}
/// Toggle/choice chip style.
pub fn chip(active: bool, emphasized: bool) -> Style {
    if active {
        Style::default()
            .bg(BLUE)
            .fg(Color::White)
            .add_modifier(Modifier::BOLD)
    } else if emphasized {
        Style::default()
    } else {
        Style::default().fg(MUTED)
    }
}
/// Action button style.
pub fn button(enabled: bool, focused: bool) -> Style {
    if !enabled {
        Style::default().bg(Color::DarkGray).fg(MUTED)
    } else if focused {
        Style::default()
            .bg(BLUE)
            .fg(Color::White)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        Style::default().bg(BLUE).fg(Color::White)
    }
}
/// Inline status badge style.
pub fn badge(tone: Tone) -> Style {
    let fg = match tone {
        Tone::Accent | Tone::Danger => Color::White,
        Tone::Neutral | Tone::Info | Tone::Success | Tone::Warning => Color::Black,
    };
    Style::default()
        .fg(fg)
        .bg(tone.color())
        .add_modifier(Modifier::BOLD)
}

/// Terminal color capability tier for post-render palette degradation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    TrueColor,
    Ansi256,
    Ansi16,
    Monochrome,
}

/// Remaps exact `BLUE` to `accent` (when provided), then degrades `(fg, bg, modifier)`
/// to the target terminal color depth while preserving contrast and selection visibility.
pub fn degrade(
    fg: Color,
    bg: Color,
    modifier: Modifier,
    depth: Depth,
    accent: Option<Color>,
) -> (Color, Color, Modifier) {
    let orig_bg = bg;
    let remap = |c: Color| match accent {
        Some(a) if c == BLUE => a,
        _ => c,
    };
    let fg = remap(fg);
    let bg = remap(bg);
    match depth {
        Depth::TrueColor => (fg, bg, modifier),
        Depth::Ansi256 => (to_ansi256(fg), to_ansi256(bg), modifier),
        Depth::Ansi16 => (to_ansi16_fg(fg), to_ansi16_bg(bg), modifier),
        Depth::Monochrome => {
            let bg_mod = if orig_bg == BLUE {
                Modifier::REVERSED
            } else if orig_bg == Color::Yellow {
                Modifier::REVERSED | Modifier::UNDERLINED
            } else if accent.is_some_and(|a| bg == a) {
                Modifier::REVERSED
            } else {
                match bg {
                    MUTED
                    | SUBTLE_BG
                    | FRESH_SELECTED_BG
                    | Color::Cyan
                    | Color::Green
                    | Color::Red
                    | Color::Magenta
                    | Color::White => Modifier::REVERSED,
                    Color::DarkGray => Modifier::DIM,
                    FRESH_BG => Modifier::empty(),
                    _ => Modifier::empty(),
                }
            };
            let mut out_mod = modifier | bg_mod;
            if bg_mod.is_empty() && matches!(fg, MUTED | Color::DarkGray) {
                out_mod |= Modifier::DIM;
            }
            if fg == Color::Red {
                out_mod |= Modifier::BOLD;
            }
            (Color::Reset, Color::Reset, out_mod)
        }
    }
}

fn rgb_dist(a: (u8, u8, u8), b: (u8, u8, u8)) -> i32 {
    (a.0 as i32 - b.0 as i32).pow(2)
        + (a.1 as i32 - b.1 as i32).pow(2)
        + (a.2 as i32 - b.2 as i32).pow(2)
}

fn to_ansi256(color: Color) -> Color {
    let Color::Rgb(r, g, b) = color else {
        return color;
    };
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let near = |v: u8| {
        (0..6)
            .min_by_key(|&i| (v as i32 - LEVELS[i] as i32).abs())
            .unwrap()
    };
    let (ri, gi, bi) = (near(r), near(g), near(b));
    let gray = (((r as i32 + g as i32 + b as i32) / 3 - 8 + 5) / 10).clamp(0, 23) as u8;
    let lv = 8 + gray * 10;
    if rgb_dist((r, g, b), (lv, lv, lv)) < rgb_dist((r, g, b), (LEVELS[ri], LEVELS[gi], LEVELS[bi]))
    {
        Color::Indexed(232 + gray)
    } else {
        Color::Indexed((16 + 36 * ri + 6 * gi + bi) as u8)
    }
}

fn indexed_to_ansi16_or_rgb(index: u8) -> Result<Color, (u8, u8, u8)> {
    const STANDARD: [Color; 16] = [
        Color::Black,
        Color::Red,
        Color::Green,
        Color::Yellow,
        Color::Blue,
        Color::Magenta,
        Color::Cyan,
        Color::Gray,
        Color::DarkGray,
        Color::LightRed,
        Color::LightGreen,
        Color::LightYellow,
        Color::LightBlue,
        Color::LightMagenta,
        Color::LightCyan,
        Color::White,
    ];
    if index < 16 {
        return Ok(STANDARD[index as usize]);
    }
    if index >= 232 {
        let lv = 8 + (index - 232) * 10;
        return Err((lv, lv, lv));
    }
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let cube = index - 16;
    let r = LEVELS[(cube / 36) as usize];
    let g = LEVELS[((cube / 6) % 6) as usize];
    let b = LEVELS[(cube % 6) as usize];
    Err((r, g, b))
}

const ANSI8: [(Color, (u8, u8, u8)); 8] = [
    (Color::Black, (0, 0, 0)),
    (Color::Red, (205, 0, 0)),
    (Color::Green, (0, 205, 0)),
    (Color::Yellow, (205, 205, 0)),
    (Color::Blue, (0, 0, 238)),
    (Color::Magenta, (205, 0, 205)),
    (Color::Cyan, (0, 205, 205)),
    (Color::Gray, (229, 229, 229)),
];

fn nearest_ansi16_rgb(rgb: (u8, u8, u8), include_dark_gray: bool) -> Color {
    let mut best = ANSI8
        .iter()
        .min_by_key(|(_, c)| rgb_dist(rgb, *c))
        .unwrap()
        .0;
    if include_dark_gray {
        let chroma = rgb.0.max(rgb.1).max(rgb.2) - rgb.0.min(rgb.1).min(rgb.2);
        // Only match DarkGray for near-achromatic colors (like MUTED) so saturated
        // mid-tones such as BLUE and Teal keep their hue instead of turning gray.
        if chroma < 48 {
            let best_rgb = ANSI8.iter().find(|(c, _)| *c == best).unwrap().1;
            if rgb_dist(rgb, (127, 127, 127)) < rgb_dist(rgb, best_rgb) {
                best = Color::DarkGray;
            }
        }
    }
    best
}

fn to_ansi16_fg(color: Color) -> Color {
    match color {
        Color::Rgb(r, g, b) => nearest_ansi16_rgb((r, g, b), true),
        Color::Indexed(index) => match indexed_to_ansi16_or_rgb(index) {
            Ok(named) => named,
            Err(rgb) => nearest_ansi16_rgb(rgb, true),
        },
        other => other,
    }
}

fn to_ansi16_bg(color: Color) -> Color {
    match color {
        SUBTLE_BG | FRESH_SELECTED_BG => Color::DarkGray,
        FRESH_BG => Color::Reset,
        Color::Rgb(r, g, b) => nearest_ansi16_rgb((r, g, b), false),
        Color::Indexed(index) => match indexed_to_ansi16_or_rgb(index) {
            Ok(named) => named,
            Err(rgb) => nearest_ansi16_rgb(rgb, false),
        },
        other => other,
    }
}
/// Key hints such as "c connect · Enter actions · Ctrl-K commands": keys in the accent
/// color, their descriptions muted, separators dimmer still.
pub fn key_hints(text: &str) -> Vec<ratatui::text::Span<'static>> {
    use ratatui::text::Span;
    // A key is a single symbol, a modifier chord (Ctrl-K), Fn, arrows, a named key,
    // or alternatives of those (Space/c, x/X); "connect/disconnect" is a description.
    fn is_key(token: &str) -> bool {
        const NAMES: &[&str] = &[
            "Enter",
            "Esc",
            "Space",
            "Tab",
            "Shift-Tab",
            "Backspace",
            "Del",
            "Delete",
            "Ins",
            "Insert",
            "Home",
            "End",
            "PgUp",
            "PgDn",
            "Up",
            "Dn",
            "空格",
            "空白鍵",
        ];
        if token.chars().count() == 1 {
            return true;
        }
        if token.contains('/') {
            return token
                .split('/')
                .all(|part| !part.is_empty() && is_key(part));
        }
        ["Ctrl-", "Ctrl+", "Alt-", "Alt+", "Shift-", "Shift+"]
            .iter()
            .any(|modifier| {
                token
                    .strip_prefix(modifier)
                    .is_some_and(|rest| !rest.is_empty())
            })
            || token.chars().all(|c| "↑↓←→".contains(c))
            || (token.starts_with('F') && token[1..].chars().all(|c| c.is_ascii_digit()))
            || NAMES.contains(&token)
    }
    let key = key();
    let description = description();
    let mut spans = Vec::new();
    let leading = text.len() - text.trim_start().len();
    if leading > 0 {
        spans.push(Span::raw(text[..leading].to_owned()));
    }
    for (index, segment) in text.trim_start().split(" · ").enumerate() {
        if index > 0 {
            spans.push(Span::styled(" · ", separator()));
        }
        let tokens: Vec<&str> = segment.split(' ').collect();
        let keys = tokens
            .iter()
            .take_while(|t| !t.is_empty() && is_key(t))
            .count();
        if keys > 0 {
            spans.push(Span::styled(tokens[..keys].join(" "), key));
        }
        if keys < tokens.len() {
            let rest = tokens[keys..].join(" ");
            spans.push(Span::styled(
                if keys > 0 { format!(" {rest}") } else { rest },
                description,
            ));
        }
    }
    spans
}
/// Key hints that fit `width` columns: whole entries only, ending in `more`
/// ("? more") when some had to be left out, so no hint is cut mid-word.
pub fn key_hints_fit(text: &str, width: usize, more: &str) -> Vec<ratatui::text::Span<'static>> {
    use ratatui::text::Line;
    let columns = |s: &str| Line::from(s).width();
    if columns(text) <= width {
        return key_hints(text);
    }
    let leading = &text[..text.len() - text.trim_start().len()];
    let entries: Vec<&str> = text.trim_start().split(" · ").collect();
    let mut kept = leading.to_owned();
    for entry in entries {
        let candidate = if kept.trim().is_empty() {
            format!("{leading}{entry}")
        } else {
            format!("{kept} · {entry}")
        };
        if columns(&candidate) + columns(" · ") + columns(more) > width {
            break;
        }
        kept = candidate;
    }
    let shown = if kept.trim().is_empty() {
        format!("{leading}{more}")
    } else {
        format!("{kept} · {more}")
    };
    if columns(&shown) > width {
        return key_hints(&super::text::truncate_cells(&shown, width, ""));
    }
    key_hints(&shown)
}
/// Splits `text` into spans, marking every case-insensitive occurrence of `query`.
pub fn mark_matches(text: &str, query: &str, base: Style) -> Vec<ratatui::text::Span<'static>> {
    use ratatui::text::Span;
    let lower = text.to_lowercase();
    let query = query.to_lowercase();
    // Lowercasing can change byte offsets outside ASCII; then mark the whole line.
    if query.is_empty() || lower.len() != text.len() {
        return if !query.is_empty() && lower.contains(&query) {
            vec![Span::styled(text.to_owned(), matched())]
        } else {
            vec![Span::styled(text.to_owned(), base)]
        };
    }
    let mut spans = Vec::new();
    let mut at = 0;
    for (start, _) in lower.match_indices(&query) {
        if start < at
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(start + query.len())
        {
            continue;
        }
        if start > at {
            spans.push(Span::styled(text[at..start].to_owned(), base));
        }
        spans.push(Span::styled(
            text[start..start + query.len()].to_owned(),
            matched(),
        ));
        at = start + query.len();
    }
    if at < text.len() || spans.is_empty() {
        spans.push(Span::styled(text[at..].to_owned(), base));
    }
    spans
}

#[cfg(test)]
#[path = "test/theme_test.rs"]
mod tests;
