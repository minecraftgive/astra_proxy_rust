use super::*;
use crate::client::preferences::{Accent, ThemeId};
use crate::kit::tokens::{self, Depth, ResolvedDensity, Role};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};

#[test]
fn selected_keep_colors_leaves_span_foregrounds_visible() {
    let pal = tokens::resolve_palette(
        ThemeId::Dark,
        Accent::Indigo,
        Depth::TrueColor,
        true,
        ResolvedDensity::Compact,
        true,
    );
    tokens::set_active(pal);
    let colors = [
        tokens::color(Role::Accent),
        tokens::color(Role::Success),
        tokens::color(Role::Danger),
        tokens::color(Role::TextMuted),
    ];
    let line = Line::from(
        colors
            .iter()
            .map(|color| Span::styled("x", Style::default().fg(*color)))
            .collect::<Vec<_>>(),
    );
    let area = Rect::new(0, 0, colors.len() as u16, 1);
    let mut buffer = Buffer::empty(area);
    Paragraph::new(line)
        .style(selected_keep_colors())
        .render(area, &mut buffer);
    for (x, color) in colors.iter().enumerate() {
        let cell = &buffer[(x as u16, 0)];
        assert_eq!(cell.fg, *color);
        assert_eq!(Some(cell.bg), selected_keep_colors().bg);
        assert_ne!(cell.fg, cell.bg);
    }
}

#[test]
fn semantic_style_helpers_follow_active_token_palette() {
    let pal = tokens::resolve_palette(
        ThemeId::Dark,
        Accent::Indigo,
        Depth::TrueColor,
        true,
        ResolvedDensity::Compact,
        true,
    );
    tokens::set_active(pal);

    assert_eq!(selected_keep_colors().bg, Some(tokens::color(Role::SelSubtle)));
    assert_eq!(panel_title(false), tokens::fg(Role::TextMuted));
    assert_eq!(
        panel_title(true),
        tokens::fg(Role::Text).add_modifier(Modifier::BOLD)
    );
    assert_eq!(border(true), tokens::fg(Role::Accent));
    assert_eq!(border(false), tokens::fg(Role::Line));
    assert_eq!(key(), tokens::fg(Role::Accent).add_modifier(Modifier::BOLD));
    assert_eq!(description(), tokens::fg(Role::TextMuted));
    assert_eq!(separator(), tokens::fg(Role::TextFaint));
    assert_eq!(label(), tokens::fg(Role::TextMuted));
    assert_eq!(tab(false), tokens::fg(Role::TextMuted));
    assert_eq!(chip(false, false), tokens::fg(Role::TextMuted));
    assert_eq!(badge(Tone::Danger).bg, Some(tokens::color(Role::Danger)));
    assert!(badge(Tone::Danger).add_modifier.contains(Modifier::BOLD));

    // Tone roles map consistently
    assert_eq!(Tone::Neutral.role(), Role::TextMuted);
    assert_eq!(Tone::Info.role(), Role::Info);
    assert_eq!(Tone::Success.role(), Role::Success);
    assert_eq!(Tone::Warning.role(), Role::Warning);
    assert_eq!(Tone::Danger.role(), Role::Danger);
    assert_eq!(Tone::Accent.role(), Role::Accent);
}

#[test]
fn ansi16_and_monochrome_palettes_never_emit_rgb() {
    for theme in [
        ThemeId::Dark,
        ThemeId::Light,
        ThemeId::Midnight,
        ThemeId::Contrast,
        ThemeId::ContrastLight,
        ThemeId::Nord,
    ] {
        let a16 = tokens::resolve_palette(
            theme,
            Accent::Indigo,
            Depth::Ansi16,
            true,
            ResolvedDensity::Compact,
            true,
        );
        for role in [
            Role::Text,
            Role::TextMuted,
            Role::TextFaint,
            Role::Accent,
            Role::AccentBg,
            Role::Success,
            Role::Warning,
            Role::Danger,
            Role::Info,
            Role::Upload,
            Role::Download,
        ] {
            let c = a16.color(role);
            assert!(
                !matches!(c, Color::Rgb(..) | Color::Indexed(_)),
                "theme={theme:?} role={role:?} leaked {c:?}"
            );
        }

        let mono = tokens::resolve_palette(
            theme,
            Accent::Indigo,
            Depth::Monochrome,
            true,
            ResolvedDensity::Compact,
            true,
        );
        for role in [Role::Text, Role::Accent, Role::Success, Role::Danger, Role::Upload, Role::Download] {
            assert_eq!(mono.color(role), Color::Reset);
        }
    }
}
