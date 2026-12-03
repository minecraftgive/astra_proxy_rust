use super::*;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph, StatefulWidget, Widget},
};

#[test]
fn colorful_selection_keeps_proxy_status_and_muted_text_visible() {
    let colors = [BLUE, Color::Green, Color::Red, MUTED];
    let line = Line::from(
        colors
            .iter()
            .map(|color| Span::styled("x", Style::default().fg(*color)))
            .collect::<Vec<_>>(),
    );
    let mut buffer = Buffer::empty(Rect::new(0, 0, 4, 2));
    // Overview connection rows apply the selection before the span styles.
    Paragraph::new(line.clone().style(selected_keep_colors()))
        .render(Rect::new(0, 0, 4, 1), &mut buffer);
    // Editor lists apply the same selection after the span styles.
    StatefulWidget::render(
        List::new([ListItem::new(line)]).highlight_style(selected_keep_colors()),
        Rect::new(0, 1, 4, 1),
        &mut buffer,
        &mut ListState::default().with_selected(Some(0)),
    );
    for y in 0..2 {
        for (x, color) in colors.iter().enumerate() {
            let cell = &buffer[(x as u16, y)];
            assert_eq!(cell.fg, *color, "semantic foreground must be preserved");
            assert_eq!(Some(cell.bg), selected_keep_colors().bg);
            assert_ne!(cell.fg, cell.bg, "selection must not hide its text");
        }
    }
}

#[test]
fn tokens_tone_and_style_helpers_follow_design_system() {
    assert_eq!(ACCENT, BLUE);
    assert_eq!(FAINT, Color::DarkGray);
    assert_eq!(FOCUS, Color::Cyan);
    assert_eq!(SUBTLE_BG, Color::Rgb(24, 28, 34));
    assert_eq!(selected_keep_colors().bg, Some(SUBTLE_BG));
    assert_eq!(UPLOAD, Color::Magenta);
    assert_eq!(DOWNLOAD, Color::Cyan);

    assert_eq!(
        [
            (Tone::Neutral.color(), Tone::Neutral.icon()),
            (Tone::Info.color(), Tone::Info.icon()),
            (Tone::Success.color(), Tone::Success.icon()),
            (Tone::Warning.color(), Tone::Warning.icon()),
            (Tone::Danger.color(), Tone::Danger.icon()),
            (Tone::Accent.color(), Tone::Accent.icon()),
        ],
        [
            (MUTED, "•"),
            (Color::Cyan, "•"),
            (Color::Green, "✓"),
            (Color::Yellow, "!"),
            (Color::Red, "✗"),
            (BLUE, "›"),
        ]
    );

    assert_eq!(
        panel_title(true),
        Style::default().add_modifier(Modifier::BOLD)
    );
    assert_eq!(panel_title(false), Style::default().fg(MUTED));
    assert_eq!(border(true), Style::default().fg(FOCUS));
    assert_eq!(border(false), Style::default().fg(FAINT));
    assert_eq!(
        key(),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    );
    assert_eq!(description(), Style::default().fg(MUTED));
    assert_eq!(separator(), Style::default().fg(FAINT));
    assert_eq!(label(), Style::default().fg(MUTED));
    assert_eq!(
        tab(true),
        Style::default()
            .bg(BLUE)
            .fg(Color::White)
            .add_modifier(Modifier::BOLD)
    );
    assert_eq!(tab(false), Style::default().fg(MUTED));
    assert_eq!(chip(true, false), tab(true));
    assert_eq!(chip(false, true), Style::default());
    assert_eq!(chip(false, false), Style::default().fg(MUTED));
    assert_eq!(
        button(true, false),
        Style::default().bg(BLUE).fg(Color::White)
    );
    assert_eq!(
        button(true, true),
        Style::default()
            .bg(BLUE)
            .fg(Color::White)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    );
    assert_eq!(
        button(false, true),
        Style::default().bg(Color::DarkGray).fg(MUTED)
    );
    assert_eq!(
        badge(Tone::Warning),
        Style::default()
            .fg(Color::Black)
            .bg(Color::Yellow)
            .add_modifier(Modifier::BOLD)
    );
    assert_eq!(
        badge(Tone::Accent),
        Style::default()
            .fg(Color::White)
            .bg(BLUE)
            .add_modifier(Modifier::BOLD)
    );
    assert_eq!(
        badge(Tone::Danger),
        Style::default()
            .fg(Color::White)
            .bg(Color::Red)
            .add_modifier(Modifier::BOLD)
    );
    for tone in [Tone::Neutral, Tone::Info, Tone::Success] {
        assert_eq!(
            badge(tone),
            Style::default()
                .fg(Color::Black)
                .bg(tone.color())
                .add_modifier(Modifier::BOLD)
        );
    }
}

#[test]
fn degrade_monochrome_preserves_selection_matches_and_hierarchy() {
    // selected() -> Reset/Reset + REVERSED
    let sel = selected();
    assert_eq!(
        degrade(
            sel.fg.unwrap(),
            sel.bg.unwrap(),
            sel.add_modifier,
            Depth::Monochrome,
            None
        ),
        (Color::Reset, Color::Reset, Modifier::REVERSED)
    );
    // active tab -> REVERSED | BOLD
    let active_tab = tab(true);
    assert_eq!(
        degrade(
            active_tab.fg.unwrap(),
            active_tab.bg.unwrap(),
            active_tab.add_modifier,
            Depth::Monochrome,
            None
        ),
        (
            Color::Reset,
            Color::Reset,
            Modifier::REVERSED | Modifier::BOLD
        )
    );
    // selected_keep_colors() row -> REVERSED (no extra DIM on MUTED fg, BOLD kept on Red fg)
    assert_eq!(
        degrade(MUTED, SUBTLE_BG, Modifier::empty(), Depth::Monochrome, None),
        (Color::Reset, Color::Reset, Modifier::REVERSED)
    );
    assert_eq!(
        degrade(
            Color::Red,
            SUBTLE_BG,
            Modifier::empty(),
            Depth::Monochrome,
            None
        ),
        (
            Color::Reset,
            Color::Reset,
            Modifier::REVERSED | Modifier::BOLD
        )
    );
    // FRESH_SELECTED_BG -> REVERSED plus existing modifiers
    assert_eq!(
        degrade(
            Color::Reset,
            FRESH_SELECTED_BG,
            Modifier::BOLD | Modifier::UNDERLINED,
            Depth::Monochrome,
            None
        ),
        (
            Color::Reset,
            Color::Reset,
            Modifier::REVERSED | Modifier::BOLD | Modifier::UNDERLINED
        )
    );
    // matched() -> REVERSED | UNDERLINED
    let m = matched();
    assert_eq!(
        degrade(
            m.fg.unwrap(),
            m.bg.unwrap(),
            m.add_modifier,
            Depth::Monochrome,
            None
        ),
        (
            Color::Reset,
            Color::Reset,
            Modifier::REVERSED | Modifier::UNDERLINED
        )
    );
    // MUTED / DarkGray fg -> DIM
    assert_eq!(
        degrade(
            MUTED,
            Color::Reset,
            Modifier::empty(),
            Depth::Monochrome,
            None
        ),
        (Color::Reset, Color::Reset, Modifier::DIM)
    );
    assert_eq!(
        degrade(
            Color::DarkGray,
            Color::Reset,
            Modifier::empty(),
            Depth::Monochrome,
            None
        ),
        (Color::Reset, Color::Reset, Modifier::DIM)
    );
    // Red fg -> BOLD
    assert_eq!(
        degrade(
            Color::Red,
            Color::Reset,
            Modifier::empty(),
            Depth::Monochrome,
            None
        ),
        (Color::Reset, Color::Reset, Modifier::BOLD)
    );
    // Disabled button bg DarkGray -> DIM
    assert_eq!(
        degrade(
            MUTED,
            Color::DarkGray,
            Modifier::empty(),
            Depth::Monochrome,
            None
        ),
        (Color::Reset, Color::Reset, Modifier::DIM)
    );
    // FRESH_BG alone -> no modifier
    assert_eq!(
        degrade(
            Color::Reset,
            FRESH_BG,
            Modifier::empty(),
            Depth::Monochrome,
            None
        ),
        (Color::Reset, Color::Reset, Modifier::empty())
    );
    // Neutral badge (Black on MUTED, BOLD) -> Reset/Reset + REVERSED | BOLD
    let neutral_badge = badge(Tone::Neutral);
    assert_eq!(
        degrade(
            neutral_badge.fg.unwrap(),
            neutral_badge.bg.unwrap(),
            neutral_badge.add_modifier,
            Depth::Monochrome,
            None
        ),
        (
            Color::Reset,
            Color::Reset,
            Modifier::REVERSED | Modifier::BOLD
        )
    );
    // Semantic colored backgrounds -> REVERSED
    for bg in [
        Color::Cyan,
        Color::Green,
        Color::Red,
        Color::Magenta,
        Color::White,
    ] {
        assert_eq!(
            degrade(Color::Black, bg, Modifier::empty(), Depth::Monochrome, None),
            (Color::Reset, Color::Reset, Modifier::REVERSED)
        );
    }
    // Custom accent (even Yellow) keeps BLUE selection REVERSED and matched REVERSED|UNDERLINED
    assert_eq!(
        degrade(
            Color::White,
            BLUE,
            Modifier::empty(),
            Depth::Monochrome,
            Some(Color::Yellow)
        ),
        (Color::Reset, Color::Reset, Modifier::REVERSED)
    );
    assert_eq!(
        degrade(
            Color::Black,
            Color::Yellow,
            Modifier::empty(),
            Depth::Monochrome,
            Some(Color::Yellow)
        ),
        (
            Color::Reset,
            Color::Reset,
            Modifier::REVERSED | Modifier::UNDERLINED
        )
    );
}

#[test]
fn degrade_ansi16_ansi256_and_accent_remap() {
    // Ansi16 token rules
    assert_eq!(
        degrade(MUTED, Color::Reset, Modifier::empty(), Depth::Ansi16, None),
        (Color::DarkGray, Color::Reset, Modifier::empty())
    );
    assert_eq!(
        degrade(
            Color::Reset,
            SUBTLE_BG,
            Modifier::empty(),
            Depth::Ansi16,
            None
        ),
        (Color::Reset, Color::DarkGray, Modifier::empty())
    );
    assert_eq!(
        degrade(
            Color::Reset,
            FRESH_SELECTED_BG,
            Modifier::empty(),
            Depth::Ansi16,
            None
        ),
        (Color::Reset, Color::DarkGray, Modifier::empty())
    );
    assert_eq!(
        degrade(
            Color::Reset,
            FRESH_BG,
            Modifier::empty(),
            Depth::Ansi16,
            None
        ),
        (Color::Reset, Color::Reset, Modifier::empty())
    );
    assert_eq!(
        degrade(BLUE, BLUE, Modifier::empty(), Depth::Ansi16, None),
        (Color::Blue, Color::Blue, Modifier::empty())
    );

    // Ansi16 post-condition: no Rgb or Indexed left for any color
    let sample_colors = [
        BLUE,
        MUTED,
        SUBTLE_BG,
        FRESH_BG,
        FRESH_SELECTED_BG,
        Color::Rgb(15, 118, 110),
        Color::Rgb(190, 18, 60),
        Color::Rgb(180, 83, 9),
        Color::Rgb(32, 32, 32),
        Color::Rgb(240, 240, 240),
    ];
    for c in sample_colors {
        let (fg, bg, _) = degrade(c, c, Modifier::empty(), Depth::Ansi16, None);
        assert!(!matches!(fg, Color::Rgb(..) | Color::Indexed(_)), "{fg:?}");
        assert!(!matches!(bg, Color::Rgb(..) | Color::Indexed(_)), "{bg:?}");
    }
    for idx in 0..=255u8 {
        let c = Color::Indexed(idx);
        let (fg, bg, _) = degrade(c, c, Modifier::empty(), Depth::Ansi16, None);
        assert!(!matches!(fg, Color::Rgb(..) | Color::Indexed(_)), "{fg:?}");
        assert!(!matches!(bg, Color::Rgb(..) | Color::Indexed(_)), "{bg:?}");
    }

    // Ansi256 post-condition: no Rgb left
    for c in sample_colors {
        let (fg, bg, _) = degrade(c, c, Modifier::empty(), Depth::Ansi256, None);
        assert!(!matches!(fg, Color::Rgb(..)), "{fg:?}");
        assert!(!matches!(bg, Color::Rgb(..)), "{bg:?}");
    }

    // Accent remap only rewrites exact BLUE
    let teal = Color::Rgb(15, 118, 110);
    let near_blue = Color::Rgb(79, 91, 214);
    assert_eq!(
        degrade(BLUE, BLUE, Modifier::BOLD, Depth::TrueColor, Some(teal)),
        (teal, teal, Modifier::BOLD)
    );
    assert_eq!(
        degrade(
            near_blue,
            Color::Blue,
            Modifier::empty(),
            Depth::TrueColor,
            Some(teal)
        ),
        (near_blue, Color::Blue, Modifier::empty())
    );
}

#[test]
fn key_hints_recognize_extended_prefixes_and_names() {
    let input = "↑↓ / PgUp/Dn scroll · Shift+↑/↓ order · Ctrl+K palette · Shift-Tab back · Del remove · Ins add";
    let spans = key_hints(input);
    let rendered: String = spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(rendered, input, "hint text must remain verbatim");

    let keys: Vec<&str> = spans
        .iter()
        .filter(|s| s.style == key())
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(
        keys,
        [
            "↑↓ / PgUp/Dn",
            "Shift+↑/↓",
            "Ctrl+K",
            "Shift-Tab",
            "Del",
            "Ins"
        ]
    );
    assert!(spans
        .iter()
        .filter(|s| s.content == " · ")
        .all(|s| s.style == separator()));
}
