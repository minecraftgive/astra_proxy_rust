//! Page 7: `Logs` — Source picker, level chips, follow toggle, search, and token-styled console (DESIGN.md §1.3).
use super::super::*;
use crate::kit::badge::chip;
use crate::kit::card::Card;
use crate::kit::text;
use crate::kit::tokens::{self, Role};
use astra_ipc::management::v2::LogLevel;
use ratatui::{
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

const LEVELS: [(LogLevel, &str); 5] = [
    (LogLevel::Trace, "trace"),
    (LogLevel::Debug, "debug"),
    (LogLevel::Info, "info"),
    (LogLevel::Warn, "warn"),
    (LogLevel::Error, "error"),
];

impl Ui {
    fn log_sources(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .rows()
            .iter()
            .map(|r| r.instance.name.clone())
            .collect();
        out.push("@manager".into());
        out.push("@tui".into());
        out
    }

    pub(in crate::ui) fn pages_logs_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        match key.code {
            KeyCode::Char('s') => {
                let sources = self.log_sources();
                if sources.is_empty() {
                    return Some(Input::Idle);
                }
                let cur = self
                    .effective_log_source()
                    .and_then(|name| sources.iter().position(|s| s == &name))
                    .unwrap_or(0);
                let next = sources[(cur + 1) % sources.len()].clone();
                self.log_source_override = Some(next.clone());
                Some(self.open_logs(next))
            }
            KeyCode::Char('f') => {
                if let Some(viewer) = self.viewer.as_mut() {
                    viewer.toggle_pause();
                }
                Some(Input::Idle)
            }
            KeyCode::Char('w') => {
                if let Some(viewer) = self.viewer.as_mut() {
                    viewer.settings.wrap = !viewer.settings.wrap;
                }
                Some(Input::Idle)
            }
            KeyCode::Left | KeyCode::Char('h') => {
                if let Some(viewer) = self.viewer.as_mut() {
                    let cur = viewer
                        .settings
                        .min_level
                        .and_then(|l| LEVELS.iter().position(|(lv, _)| *lv == l))
                        .unwrap_or(2);
                    let next = LEVELS[cur.saturating_sub(1)].0;
                    viewer.settings.min_level = Some(next);
                }
                Some(Input::Idle)
            }
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(viewer) = self.viewer.as_mut() {
                    let cur = viewer
                        .settings
                        .min_level
                        .and_then(|l| LEVELS.iter().position(|(lv, _)| *lv == l))
                        .unwrap_or(2);
                    let next = LEVELS[(cur + 1).min(LEVELS.len() - 1)].0;
                    viewer.settings.min_level = Some(next);
                }
                Some(Input::Idle)
            }
            _ => None,
        }
    }

    pub(super) fn render_page_logs(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let following = self.viewer.as_ref().is_none_or(|v| !v.paused());
        let follow_span = Span::styled(
            format!(
                "{} {} ",
                if following { g.running } else { g.stopped },
                t("Follow")
            ),
            if following {
                pal.fg(Role::Success)
            } else {
                pal.fg(Role::TextFaint)
            },
        );
        let card = Card::new(t("Logs"))
            .focused(true)
            .right(vec![follow_span])
            .render(f, area);
        let r = card.inner;
        if r.width < 10 || r.height < 2 {
            return;
        }

        // Toolbar line: Source <name> ▾   Level trace debug info warn error   / Search
        let src_name = self
            .viewer
            .as_ref()
            .map(|v| v.name.as_str())
            .or_else(|| self.log_source_override.as_deref())
            .or_else(|| self.active_core().map(|row| row.instance.name.as_str()))
            .unwrap_or("@tui");
        let min_lvl = self
            .viewer
            .as_ref()
            .and_then(|v| v.settings.min_level)
            .unwrap_or(LogLevel::Info);

        let mut spans = vec![
            Span::styled(format!(" {} ", t("Source")), pal.fg(Role::TextMuted)),
            Span::styled(
                format!("{src_name} {}  ", g.chevron_d),
                pal.fg(Role::Accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("{} ", t("Level")), pal.fg(Role::TextMuted)),
        ];
        for (lvl, name) in LEVELS {
            spans.push(chip(name, lvl == min_lvl));
        }
        if let Some(viewer) = &self.viewer {
            if !viewer.settings.search.is_empty() {
                spans.push(Span::raw("  "));
                spans.push(Span::styled(
                    "/ ",
                    pal.fg(Role::Accent).add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    text::truncate_cells(&viewer.settings.search, 16, g.ellipsis),
                    pal.fg(Role::Accent).add_modifier(Modifier::BOLD),
                ));
            }
        }
        f.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(r.x, r.y, r.width, 1),
        );

        let body = Rect::new(r.x, r.y + 1, r.width, r.height.saturating_sub(1));
        if let Some(viewer) = &self.viewer {
            crate::logs::render_embedded(viewer, f, body);
        } else {
            crate::kit::state::render_empty(
                f,
                body,
                g.dash,
                t("Waiting for log stream…"),
                Some(src_name),
                Some(&format!("s {}", t("switch source"))),
                Role::TextMuted,
            );
        }
    }
}
