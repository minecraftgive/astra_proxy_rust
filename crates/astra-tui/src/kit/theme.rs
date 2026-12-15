//! Shared semantic styles backed exclusively by `crate::kit::tokens`.
use crate::kit::tokens::{self, ActivePalette, Role};
use ratatui::style::{Color, Modifier, Style};

pub use crate::kit::tokens::Depth;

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
    pub fn role(self) -> Role {
        match self {
            Self::Neutral => Role::TextMuted,
            Self::Info => Role::Info,
            Self::Success => Role::Success,
            Self::Warning => Role::Warning,
            Self::Danger => Role::Danger,
            Self::Accent => Role::Accent,
        }
    }

    pub fn color(self) -> Color {
        tokens::color(self.role())
    }

    pub fn icon(self) -> &'static str {
        let g = tokens::glyphs();
        match self {
            Self::Neutral | Self::Info => "•",
            Self::Success => g.ok,
            Self::Warning => g.warn,
            Self::Danger => g.fail,
            Self::Accent => g.chevron_r,
        }
    }
}

/// The row, tab or choice under the cursor; high-contrast foreground on accent background.
pub fn selected() -> Style {
    let pal = tokens::active();
    let mut st = pal.style(Role::OnAccent, Role::AccentBg);
    if pal.high_contrast {
        st = st.add_modifier(Modifier::BOLD);
    }
    st
}

/// Cursor row whose spans carry meaning in their colors (highlighted values).
/// Leave the foreground unset: list highlights are applied after span styles.
pub fn selected_keep_colors() -> Style {
    tokens::bg(Role::SelSubtle)
}

/// A focused pane's cursor when keyboard focus has moved to a neighbouring pane.
pub fn selected_inactive() -> Style {
    tokens::bg(Role::SelSubtle)
}

/// Text matching the current search or filter.
pub fn matched() -> Style {
    tokens::style(Role::OnToneDark, Role::Match)
}

/// Panel title: bold primary text when focused, muted otherwise.
pub fn panel_title(focused: bool) -> Style {
    if focused {
        tokens::fg(Role::Text).add_modifier(Modifier::BOLD)
    } else {
        tokens::fg(Role::TextMuted)
    }
}

/// Panel border: accent highlight when focused, hairline otherwise.
pub fn border(focused: bool) -> Style {
    tokens::fg(if focused { Role::Accent } else { Role::Line })
}

/// Key cap style in hint lines.
pub fn key() -> Style {
    tokens::fg(Role::Accent).add_modifier(Modifier::BOLD)
}

/// Secondary description text in hint lines and empty states.
pub fn description() -> Style {
    tokens::fg(Role::TextMuted)
}

/// Separator glyph style (`·`, `│`).
pub fn separator() -> Style {
    tokens::fg(Role::TextFaint)
}

/// Field label style.
pub fn label() -> Style {
    tokens::fg(Role::TextMuted)
}

/// Page tab style.
pub fn tab(active: bool) -> Style {
    if active {
        selected().add_modifier(Modifier::BOLD)
    } else {
        tokens::fg(Role::TextMuted)
    }
}

/// Toggle/choice chip style.
pub fn chip(active: bool, emphasized: bool) -> Style {
    if active {
        selected().add_modifier(Modifier::BOLD)
    } else if emphasized {
        tokens::fg(Role::Text)
    } else {
        tokens::fg(Role::TextMuted)
    }
}

/// Action button style.
pub fn button(enabled: bool, focused: bool) -> Style {
    if !enabled {
        tokens::style(Role::TextMuted, Role::SelSubtle)
    } else if focused {
        selected().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        selected()
    }
}

/// Inline status badge style.
pub fn badge(tone: Tone) -> Style {
    let pal = tokens::active();
    let bg_role = tone.role();
    let fg_role = ActivePalette::on_tone_role(bg_role);
    pal.style(fg_role, bg_role).add_modifier(Modifier::BOLD)
}

/// Key hints such as "c connect · Enter actions · Ctrl-K commands": keys in the accent
/// color, their descriptions muted, separators dimmer still.
pub fn key_hints(text: &str) -> Vec<ratatui::text::Span<'static>> {
    use ratatui::text::Span;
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
