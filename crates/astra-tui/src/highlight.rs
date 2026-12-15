//! Lexical highlighting for single field values using semantic design tokens.
#[cfg(test)]
use crate::client::highlight::flavor;
pub use crate::client::highlight::Flavor;
use crate::kit::tokens::{self, Role};
#[cfg(test)]
use ratatui::style::Color;
use ratatui::{
    style::{Modifier, Style},
    text::Span,
};

fn render(tokens_in: Vec<crate::client::highlight::Token>) -> Vec<Span<'static>> {
    use crate::client::highlight::TokenKind;
    tokens_in
        .into_iter()
        .map(|token| {
            let role = match token.style.kind {
                TokenKind::Plain => None,
                TokenKind::Punctuation => Some(Role::TextMuted),
                TokenKind::Number => Some(Role::Warning),
                TokenKind::Address => Some(Role::Info),
                TokenKind::Mark => Some(Role::Upload),
                TokenKind::Comment => Some(Role::TextFaint),
                TokenKind::Direct => Some(Role::Success),
                TokenKind::Block => Some(Role::Danger),
                TokenKind::Proxy => Some(Role::Accent),
            };
            let mut style = role.map(tokens::fg).unwrap_or_else(Style::default);
            if token.style.strong {
                style = style.add_modifier(Modifier::BOLD);
            }
            Span::styled(token.content, style)
        })
        .collect()
}

pub fn spans(text: &str, flavor: Flavor) -> Vec<Span<'static>> {
    render(crate::client::highlight::spans(text, flavor))
}

#[cfg(test)]
pub fn item(text: &str, flavor: Flavor) -> Vec<Span<'static>> {
    render(crate::client::highlight::item(text, flavor))
}

#[cfg(test)]
fn action(text: &str) -> Vec<Span<'static>> {
    render(crate::client::highlight::action(text))
}

#[cfg(test)]
fn geosite(text: &str) -> Vec<Span<'static>> {
    render(crate::client::highlight::geosite(text))
}

#[cfg(test)]
fn regex(text: &str) -> Vec<Span<'static>> {
    render(crate::client::highlight::regex(text))
}

#[cfg(test)]
fn marks(text: &str, chars: &[char], _: Color) -> Vec<Span<'static>> {
    render(crate::client::highlight::marks(
        text,
        chars,
        crate::client::highlight::TokenKind::Mark,
    ))
}

/// Inserts the text cursor `▏` before the `cursor`-th character.
pub fn with_cursor(spans: Vec<Span<'static>>, cursor: usize) -> Vec<Span<'static>> {
    let mut out = Vec::with_capacity(spans.len() + 2);
    let mut seen = 0;
    let mut placed = false;
    for span in spans {
        let count = span.content.chars().count();
        if !placed && cursor <= seen + count {
            let at = cursor - seen;
            let (before, after): (String, String) = (
                span.content.chars().take(at).collect(),
                span.content.chars().skip(at).collect(),
            );
            if !before.is_empty() {
                out.push(Span::styled(before, span.style));
            }
            out.push(Span::styled("▏", tokens::fg(Role::Accent)));
            if !after.is_empty() {
                out.push(Span::styled(after, span.style));
            }
            placed = true;
        } else {
            out.push(span);
        }
        seen += count;
    }
    if !placed {
        out.push(Span::styled("▏", tokens::fg(Role::Accent)));
    }
    out
}

#[cfg(test)]
#[path = "test/highlight_test.rs"]
mod tests;
