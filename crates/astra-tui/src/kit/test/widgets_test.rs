use super::*;
use ratatui::{backend::TestBackend, text::Text, widgets::ListItem, Terminal};

#[test]
fn list_geometry_uses_renderer_scroll_after_two_line_selection_and_resize() {
    let mut state = ListState::default().with_selected(Some(8));
    for (width, height) in [(24, 8), (16, 6), (1, 1)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut rendered = RenderedRows::default();
        terminal
            .draw(|frame| {
                let area = frame.area();
                let block = Panel::new("Profiles").block();
                let content = block.inner(area);
                let items = (0..10)
                    .map(|index| ListItem::new(Text::from(format!("{index}\nstate"))))
                    .collect::<Vec<_>>();
                rendered = SelectableList::render(
                    frame,
                    List::new(items).block(block),
                    area,
                    content,
                    &mut state,
                    10,
                    2,
                );
            })
            .unwrap();
        assert_eq!(rendered.offset, state.offset());
        if width > 1 {
            assert!(rendered.offset > 0);
            assert!(rendered.rows.iter().any(|row| row.index == 8));
            assert_eq!(rendered.visible_capacity, (height as usize - 2) / 2);
        } else {
            assert!(rendered.rows.is_empty());
        }
    }
}

#[test]
fn panel_supports_focus_tone_and_bottom_hints_with_same_inner_geometry() {
    let area = Rect::new(0, 0, 36, 6);
    let plain_inner = Panel::new(" Plain ").block().inner(area);
    let rich_inner = Panel::new(" Danger ")
        .focused(true)
        .tone(Tone::Danger)
        .hints(Line::from(theme::key_hints("y confirm · Esc cancel")))
        .block()
        .inner(area);
    assert_eq!(plain_inner, rich_inner);

    let mut terminal = Terminal::new(TestBackend::new(36, 6)).unwrap();
    terminal
        .draw(|frame| {
            Panel::new(" Focused ")
                .focused(true)
                .hints(Line::from(theme::key_hints("Enter ok")))
                .render(frame, frame.area());
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(0, 0)].symbol(), "╭");
    assert_eq!(buf[(0, 0)].fg, crate::kit::tokens::color(crate::kit::tokens::Role::Accent));
    assert!(buf[(2, 0)]
        .modifier
        .contains(ratatui::style::Modifier::BOLD));
    let bottom: String = (0..36).map(|x| buf[(x, 5)].symbol()).collect();
    assert!(
        bottom.contains("Enter ok"),
        "missing bottom hints: {bottom}"
    );

    // Tone overrides focus border color
    terminal
        .draw(|frame| {
            Panel::new(" Alert ")
                .focused(true)
                .tone(Tone::Danger)
                .render(frame, frame.area());
        })
        .unwrap();
    assert_eq!(
        terminal.backend().buffer()[(0, 0)].fg,
        crate::kit::tokens::color(crate::kit::tokens::Role::Danger)
    );
}

#[test]
fn badge_key_value_empty_state_and_meter_primitives() {
    let b = badge("PAUSED 12:00:01", Tone::Warning);
    assert_eq!(b.content.as_ref(), " PAUSED 12:00:01 ");
    assert_eq!(b.style, theme::badge(Tone::Warning));

    let kv_en = key_value("Target", vec![Span::raw("example.com")], 10);
    assert_eq!(kv_en.spans[0].content.as_ref(), "Target    ");
    assert_eq!(kv_en.spans[0].style, theme::label());
    assert_eq!(text::width(&kv_en.spans[0].content), 10);

    let kv_cjk = key_value("目标", vec![Span::raw("example.com")], 10);
    assert_eq!(text::width(&kv_cjk.spans[0].content), 10);

    let kv_overflow = key_value("Worker generation", vec![Span::raw("3")], 6);
    assert_eq!(kv_overflow.spans[0].content.as_ref(), "Worker generation ");

    assert_eq!(meter(0, 0, 100, 10).content.as_ref(), "░░░░░░░░░░");
    assert_eq!(meter(50, 0, 100, 10).content.as_ref(), "█████░░░░░");
    assert_eq!(meter(100, 0, 100, 10).content.as_ref(), "██████████");
    assert_eq!(meter(150, 0, 100, 10).content.as_ref(), "██████████");
    assert_eq!(meter(5, 10, 100, 10).content.as_ref(), "░░░░░░░░░░");
    assert_eq!(meter(10, 10, 10, 4).content.as_ref(), "░░░░");
    assert_eq!(
        meter(50, 0, 100, 10).style.fg,
        Some(crate::kit::tokens::color(crate::kit::tokens::Role::TextFaint))
    );

    for (w, h) in [(32, 4), (4, 2), (1, 1)] {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|frame| {
                empty_state(
                    frame,
                    frame.area(),
                    "No profile yet.",
                    Some("n new · : commands"),
                );
            })
            .unwrap();
        if w == 32 {
            let buf = terminal.backend().buffer();
            let row0: String = (0..w).map(|x| buf[(x, 0)].symbol()).collect();
            let row1: String = (0..w).map(|x| buf[(x, 1)].symbol()).collect();
            assert!(row0.starts_with(" No profile yet."));
            assert_eq!(buf[(1, 0)].fg, crate::kit::tokens::color(crate::kit::tokens::Role::TextMuted));
            assert!(row1.starts_with(" n new · : commands"));
            assert_eq!(buf[(1, 1)].fg, crate::kit::tokens::color(crate::kit::tokens::Role::Accent));
        }
    }
}
