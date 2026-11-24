use super::*;
use ratatui::{backend::TestBackend, layout::Rect, style::Style, widgets::Paragraph, Terminal};

#[test]
fn low_color_terminals_receive_supported_styles() {
    assert!(matches!(
        terminal_color(Color::Rgb(64, 128, 230), 256),
        Color::Indexed(_)
    ));
    assert!(!matches!(
        terminal_color(Color::Rgb(64, 128, 230), 8),
        Color::Indexed(_) | Color::Rgb(..)
    ));
    assert_eq!(terminal_color(Color::Reset, 8), Color::Reset);
}

#[test]
fn reduced_and_off_keep_static_spinner_and_intervals() {
    for mode in [MotionMode::Reduced, MotionMode::Off] {
        let motion = Motion::new(mode);
        assert_eq!(motion.mode(), mode);
        assert_eq!(motion.spinner(), "⟳");
        assert!(motion.frame_interval() > Duration::ZERO);
        assert!(!motion.marquee_running());
    }
}

#[test]
fn persistent_content_is_never_restyled() {
    let motion = Motion::new(MotionMode::Normal);
    let mut terminal = Terminal::new(TestBackend::new(12, 5)).unwrap();
    let paint = |f: &mut Frame<'_>| {
        let area = f.area();
        f.render_widget(Paragraph::new("› item\n│ border"), area);
        f.buffer_mut()
            .set_style(area, Style::default().fg(Color::Cyan));
    };
    terminal
        .draw(|f| {
            paint(f);
            motion.finish_frame(f);
        })
        .unwrap();
    let settled = terminal.backend().buffer().clone();
    terminal
        .draw(|f| {
            paint(f);
            motion.finish_frame(f);
        })
        .unwrap();
    assert_eq!(terminal.backend().buffer(), &settled);
}

#[test]
fn accent_and_depth_restyle_finished_frames() {
    let motion = Motion::new(MotionMode::Normal);
    let mut terminal = Terminal::new(TestBackend::new(4, 1)).unwrap();
    let paint = |f: &mut Frame<'_>| {
        let area = f.area();
        f.buffer_mut()
            .set_style(area, Style::default().bg(BLUE).fg(Color::Rgb(1, 2, 3)));
    };
    motion.set_palette(
        Color::Rgb(21, 128, 61),
        super::super::settings::ColorDepth::TrueColor,
    );
    terminal
        .draw(|f| {
            paint(f);
            motion.finish_frame(f);
        })
        .unwrap();
    let cell = &terminal.backend().buffer()[(0, 0)];
    assert_eq!(cell.bg, Color::Rgb(21, 128, 61));
    assert_eq!(cell.fg, Color::Rgb(1, 2, 3), "other colors untouched");
    motion.set_palette(BLUE, super::super::settings::ColorDepth::Monochrome);
    terminal
        .draw(|f| {
            paint(f);
            motion.finish_frame(f);
        })
        .unwrap();
    assert_eq!(terminal.backend().buffer()[(0, 0)].bg, Color::Reset);
    motion.set_palette(BLUE, super::super::settings::ColorDepth::Ansi256);
    terminal
        .draw(|f| {
            paint(f);
            motion.finish_frame(f);
        })
        .unwrap();
    assert!(matches!(
        terminal.backend().buffer()[(0, 0)].bg,
        Color::Indexed(_)
    ));
}

#[test]
fn marquee_sweeps_focused_borders_and_selections() {
    use ratatui::widgets::{Block, Borders};
    let paint = |f: &mut Frame<'_>| {
        f.render_widget(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(FOCUS_MARK)),
            Rect::new(0, 0, 20, 6),
        );
        f.buffer_mut().set_style(
            Rect::new(1, 2, 18, 1),
            Style::default().bg(SELECTED_MARK).fg(Color::White),
        );
    };
    let draw = |motion: &Motion| {
        let mut terminal = Terminal::new(TestBackend::new(20, 6)).unwrap();
        terminal
            .draw(|f| {
                paint(f);
                motion.finish_frame(f);
            })
            .unwrap();
        terminal.backend().buffer().clone()
    };
    // Off: marks map back to the normal colors.
    let motion = Motion::new(MotionMode::Off);
    let plain = draw(&motion);
    assert_eq!(plain[(0, 0)].fg, Color::Cyan);
    assert_eq!(plain[(5, 2)].bg, BLUE);
    assert!(!motion.marquee_running());
    // Set the field directly: the selection mark flag is process-wide.
    motion.marquee.set(Marquee {
        border: true,
        text: true,
        background: true,
        ..Default::default()
    });
    let lit = draw(&motion);
    let border: Vec<_> = [(0, 0), (10, 0), (19, 3), (10, 5), (0, 3)]
        .map(|p| lit[p].fg)
        .into();
    assert!(border
        .iter()
        .all(|c| matches!(c, Color::Rgb(..)) && *c != FOCUS_MARK));
    assert!(
        border.windows(2).any(|w| w[0] != w[1]),
        "colors vary linearly across the border"
    );
    assert_ne!(lit[(5, 2)].bg, lit[(12, 2)].bg);
    assert_ne!(lit[(5, 2)].bg, SELECTED_MARK);
    assert_eq!(lit[(5, 3)], plain[(5, 3)], "other content is untouched");
    // Without Normal motion the colors stand still and need no frames.
    assert_eq!(draw(&motion), lit);
    assert!(!motion.marquee_running());
    let moving = Motion::new(MotionMode::Normal);
    moving.marquee.set(motion.marquee.get());
    draw(&moving);
    assert!(moving.marquee_running());
}

#[test]
fn status_marquee_width_and_true_color() {
    let paint = |f: &mut Frame<'_>| {
        f.buffer_mut()
            .set_style(Rect::new(0, 0, 24, 1), Style::default().fg(STATUS_MARK));
        f.buffer_mut().set_style(
            Rect::new(0, 1, 24, 1),
            Style::default().fg(Color::Rgb(64, 128, 230)),
        );
    };
    let draw = |motion: &Motion| {
        let mut terminal = Terminal::new(TestBackend::new(24, 2)).unwrap();
        terminal
            .draw(|f| {
                paint(f);
                motion.finish_frame(f);
            })
            .unwrap();
        terminal.backend().buffer().clone()
    };
    let motion = Motion::new(MotionMode::Off);
    motion.set_palette(BLUE, super::super::settings::ColorDepth::Ansi16);
    assert!(
        !matches!(draw(&motion)[(0, 0)].fg, Color::Rgb(..)),
        "off: a plain color"
    );
    let status = Marquee {
        status: true,
        width: 12.0,
        ..Default::default()
    };
    motion.marquee.set(status);
    let reduced = draw(&motion);
    assert!(
        !matches!(reduced[(3, 0)].fg, Color::Rgb(..)),
        "16 colors without true color"
    );
    motion.marquee.set(Marquee {
        true_color: true,
        ..status
    });
    let lit = draw(&motion);
    assert!(
        matches!(lit[(3, 0)].fg, Color::Rgb(..)),
        "marquee cells stay 24-bit"
    );
    assert!(
        !matches!(lit[(3, 1)].fg, Color::Rgb(..)),
        "other cells are still reduced"
    );
    // One rainbow per 12 cells: cell 0 and cell 12 share a color, cell 6 does not.
    assert_eq!(lit[(0, 0)].fg, lit[(12, 0)].fg);
    assert_ne!(lit[(0, 0)].fg, lit[(6, 0)].fg);
}

#[test]
fn hsl_hits_primary_hues() {
    assert_eq!(hsl(0.0, 1.0, 0.5), Color::Rgb(255, 0, 0));
    assert_eq!(hsl(120.0, 1.0, 0.5), Color::Rgb(0, 255, 0));
    assert_eq!(hsl(-120.0, 1.0, 0.5), Color::Rgb(0, 0, 255));
}
