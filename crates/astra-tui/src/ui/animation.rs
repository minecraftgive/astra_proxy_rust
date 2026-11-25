//! Presentation-only motion and frame post-processing.
use astra_tui_kit::theme::{BLUE, SELECTED_KEEP_MARK, SELECTED_MARK};
use ratatui::{style::Color, Frame};
use std::{
    cell::Cell,
    sync::OnceLock,
    time::{Duration, Instant},
};

pub(crate) fn notify() -> &'static tokio::sync::Notify {
    static NOTIFY: OnceLock<tokio::sync::Notify> = OnceLock::new();
    NOTIFY.get_or_init(tokio::sync::Notify::new)
}
pub(crate) fn wake() {
    notify().notify_one();
}

pub use astra_client::motion::{Marquee, MotionMode};
pub(super) const FOCUS_MARK: Color = Color::Rgb(0, 215, 214);
pub(super) const STATUS_MARK: Color = Color::Rgb(140, 147, 160);

#[derive(Clone, Copy)]
struct Palette {
    accent: Option<Color>,
    no_color: bool,
    color_count: u16,
}

pub(super) struct Motion {
    mode: Cell<MotionMode>,
    epoch: Instant,
    frame: Duration,
    detected: Option<u16>,
    palette: Cell<Palette>,
    marquee: Cell<Marquee>,
    marquee_seen: Cell<bool>,
}
impl Motion {
    pub(super) fn new(mode: MotionMode) -> Self {
        let remote =
            std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some();
        let detected = if cfg!(test) {
            Some(u16::MAX)
        } else {
            std::env::var_os("NO_COLOR")
                .is_none()
                .then(crossterm::style::available_color_count)
        };
        let palette = Palette {
            accent: None,
            no_color: detected.is_none(),
            color_count: detected.unwrap_or(u16::MAX),
        };
        Self {
            mode: Cell::new(mode),
            epoch: Instant::now(),
            frame: Duration::from_millis(if remote { 67 } else { 34 }),
            detected,
            palette: Cell::new(palette),
            marquee: Default::default(),
            marquee_seen: Default::default(),
        }
    }
    pub(super) fn mode(&self) -> MotionMode {
        self.mode.get()
    }
    pub(super) fn set_mode(&self, mode: MotionMode) {
        self.mode.set(mode);
    }
    pub(super) fn set_palette(&self, accent: Color, depth: super::settings::ColorDepth) {
        use super::settings::ColorDepth::*;
        let (no_color, color_count) = match depth {
            Auto => (self.detected.is_none(), self.detected.unwrap_or(u16::MAX)),
            TrueColor => (false, u16::MAX),
            Ansi256 => (false, 256),
            Ansi16 => (false, 16),
            Monochrome => (true, 0),
        };
        self.palette.set(Palette {
            accent: (accent != BLUE).then_some(accent),
            no_color,
            color_count,
        });
    }
    pub(super) fn detected_colors(&self) -> Option<u16> {
        self.detected
    }
    pub(super) fn marquee(&self) -> Marquee {
        self.marquee.get()
    }
    pub(super) fn set_marquee(&self, marquee: Marquee) {
        self.marquee.set(marquee);
        astra_tui_kit::theme::set_selection_mark(marquee.text || marquee.background);
    }
    pub(super) fn marquee_interval(&self) -> Duration {
        Duration::from_secs_f32(1.0 / f32::from(self.marquee.get().fps.max(1)))
    }
    pub(super) fn draw_interval(&self) -> Duration {
        if self.marquee_running() {
            self.frame.min(self.marquee_interval())
        } else {
            self.frame
        }
    }
    pub(super) fn marquee_running(&self) -> bool {
        self.mode() == MotionMode::Normal && self.marquee.get().any() && self.marquee_seen.get()
    }
    pub(super) fn frame_interval(&self) -> Duration {
        self.frame
    }
    pub(super) fn spinner(&self) -> &'static str {
        if self.mode() != MotionMode::Normal {
            return "⟳";
        }
        const FRAMES: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];
        FRAMES[(self.epoch.elapsed().as_millis() / 80 % 8) as usize]
    }
    pub(super) fn finish_frame(&self, f: &mut Frame<'_>) {
        let (marquee, palette, width) = (
            self.marquee.get(),
            self.palette.get(),
            f.area().width as usize,
        );
        let phase = if self.mode() == MotionMode::Normal {
            self.epoch.elapsed().as_secs_f32() * marquee.speed
        } else {
            0.0
        };
        let step = 360.0 / marquee.width.max(2.0);
        let mut seen = false;
        for (i, cell) in f.buffer_mut().content.iter_mut().enumerate() {
            let hue = if width > 0 {
                (i % width + i / width) as f32 * step - phase
            } else {
                0.0
            };
            let mut keep = false;
            match cell.fg {
                c if c == FOCUS_MARK => {
                    (seen, keep) = (seen | marquee.border, keep | marquee.border);
                    cell.set_fg(if marquee.border {
                        hsl(hue, 0.85, 0.6)
                    } else {
                        Color::Cyan
                    });
                }
                c if c == STATUS_MARK => {
                    let on = marquee.status || marquee.indicator;
                    (seen, keep) = (seen | on, keep | on);
                    cell.set_fg(if on {
                        hsl(hue, 0.85, 0.68)
                    } else {
                        Color::Green
                    });
                }
                _ => {}
            }
            if matches!(cell.bg, SELECTED_MARK | SELECTED_KEEP_MARK) {
                let orig = if cell.bg == SELECTED_MARK {
                    BLUE
                } else {
                    Color::Rgb(24, 28, 34)
                };
                if marquee.text || marquee.background {
                    (seen, keep) = (true, true);
                    match (marquee.text, marquee.background) {
                        (true, true) => {
                            cell.set_bg(hsl(hue, 0.7, 0.36));
                            cell.set_fg(hsl(hue + 180.0, 0.9, 0.8));
                        }
                        (false, true) => {
                            cell.set_bg(hsl(hue, 0.7, 0.4));
                            cell.set_fg(Color::White);
                        }
                        _ => {
                            cell.set_bg(orig);
                            cell.set_fg(hsl(hue, 0.9, 0.74));
                        }
                    }
                } else {
                    cell.set_bg(orig);
                }
            }
            if let Some(accent) = palette.accent {
                if cell.fg == BLUE {
                    cell.set_fg(accent);
                }
                if cell.bg == BLUE {
                    cell.set_bg(accent);
                }
            }
            if !(marquee.true_color && keep) && (palette.no_color || palette.color_count < u16::MAX)
            {
                let map = |c| {
                    if palette.no_color {
                        Color::Reset
                    } else {
                        terminal_color(c, palette.color_count)
                    }
                };
                cell.set_fg(map(cell.fg));
                cell.set_bg(map(cell.bg));
            }
        }
        self.marquee_seen.set(seen);
    }
}
fn hsl(hue: f32, s: f32, l: f32) -> Color {
    let h = hue.rem_euclid(360.0) / 60.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u8 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let ch = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Color::Rgb(ch(r), ch(g), ch(b))
}
fn terminal_color(color: Color, count: u16) -> Color {
    let Color::Rgb(r, g, b) = color else {
        return color;
    };
    let dist = |c: (u8, u8, u8)| {
        (r as i32 - c.0 as i32).pow(2)
            + (g as i32 - c.1 as i32).pow(2)
            + (b as i32 - c.2 as i32).pow(2)
    };
    if count < 256 {
        const ANSI: [(Color, (u8, u8, u8)); 8] = [
            (Color::Black, (0, 0, 0)),
            (Color::Red, (205, 0, 0)),
            (Color::Green, (0, 205, 0)),
            (Color::Yellow, (205, 205, 0)),
            (Color::Blue, (0, 0, 238)),
            (Color::Magenta, (205, 0, 205)),
            (Color::Cyan, (0, 205, 205)),
            (Color::Gray, (229, 229, 229)),
        ];
        return ANSI.iter().min_by_key(|(_, c)| dist(*c)).unwrap().0;
    }
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let near = |v: u8| {
        (0..6)
            .min_by_key(|&i| (v as i32 - LEVELS[i] as i32).abs())
            .unwrap()
    };
    let (ri, gi, bi) = (near(r), near(g), near(b));
    let gray = (((r as i32 + g as i32 + b as i32) / 3 - 8 + 5) / 10).clamp(0, 23) as u8;
    let lv = 8 + gray * 10;
    if dist((lv, lv, lv)) < dist((LEVELS[ri], LEVELS[gi], LEVELS[bi])) {
        Color::Indexed(232 + gray)
    } else {
        Color::Indexed((16 + 36 * ri + 6 * gi + bi) as u8)
    }
}
#[cfg(test)]
#[path = "../test/ui_animation_test.rs"]
mod tests;
