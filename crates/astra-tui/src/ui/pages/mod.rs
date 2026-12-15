//! The 10 unified IA pages (DESIGN.md §1.1 & §7.1).
mod connections;
mod diagnostics;
mod dns;
mod logs;
mod monitor;
mod overview;
mod profiles;
mod proxies;
mod rules;
mod settings;

use super::shell::*;
use super::*;
use crate::kit::card::render_vdivider;
use crate::kit::state::render_empty;
use crate::kit::tokens::{self, Role};
use ratatui::layout::Rect;

/// Split `area` horizontally into left (`pct%`) and right panes with a compact vertical divider.
pub(super) fn split_lr(area: Rect, pct: u16, min_left: u16) -> (Rect, Rect, Option<u16>) {
    let comfy = tokens::is_comfortable();
    let gap = u16::from(!comfy);
    let lw = (((area.width as u32 * pct as u32) / 100) as u16)
        .max(min_left)
        .min(area.width.saturating_sub(16 + gap));
    let left = Rect::new(area.x, area.y, lw, area.height);
    let div_x = (!comfy).then_some(area.x + lw);
    let right_x = area.x + lw + gap;
    let right = Rect::new(
        right_x,
        area.y,
        area.right().saturating_sub(right_x),
        area.height,
    );
    (left, right, div_x)
}

pub(super) fn draw_vdivider(f: &mut Frame<'_>, area: Rect, div_x: Option<u16>) {
    if let Some(x) = div_x {
        render_vdivider(f, x, area.y, area.height);
    }
}

impl Ui {
    /// Guard for live-only pages when stopped / offline / no profile (DESIGN.md §1.3 & §8).
    pub(super) fn render_live_guard(&self, f: &mut Frame<'_>, area: Rect) -> bool {
        if self.live().is_some() {
            return false;
        }
        let g = tokens::glyphs();
        if !self.runtime.manager_error.is_empty() {
            render_empty(
                f,
                area,
                g.warn,
                t("Manager disconnected — reconnecting…"),
                Some(&self.runtime.manager_error),
                Some(&format!("r {}", t("Retry"))),
                Role::Warning,
            );
            return true;
        }
        if self.active_core().is_none() && !self.is_direct_core() {
            render_empty(
                f,
                area,
                g.stopped,
                t("No profiles yet"),
                Some("~/.astra/config/configs/*.toml"),
                Some(&format!("n {} · i {}", t("New profile"), t("Import"))),
                Role::TextMuted,
            );
            return true;
        }
        render_empty(
            f,
            area,
            g.stopped,
            t("Stopped"),
            Some(t("Start the core to see live data")),
            Some(&format!("s {}", t("Start"))),
            Role::TextMuted,
        );
        true
    }

    pub(super) fn render_active_page(&self, f: &mut Frame<'_>, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        // Empty-profile guard on all pages except Profiles & Settings (when not Direct Core).
        if !self.is_direct_core()
            && self.active_core().is_none()
            && !matches!(self.page, PROFILES | SETTINGS)
        {
            let g = tokens::glyphs();
            render_empty(
                f,
                area,
                g.stopped,
                t("No profiles yet"),
                Some("~/.astra/config/configs/*.toml"),
                Some(&format!("n {} · i {}", t("New profile"), t("Import"))),
                Role::TextMuted,
            );
            return;
        }
        match self.page {
            OVERVIEW => self.render_page_overview(f, area),
            PROXIES => self.render_page_proxies(f, area),
            CONNECTIONS => self.render_page_connections(f, area),
            DNS => self.render_page_dns(f, area),
            RULES => self.render_page_rules(f, area),
            PROFILES => self.render_page_profiles(f, area),
            LOGS => self.render_page_logs(f, area),
            MONITOR => self.render_page_monitor(f, area),
            DIAGNOSTICS => self.render_page_diagnostics(f, area),
            SETTINGS => self.render_page_settings(f, area),
            _ => self.render_page_overview(f, area),
        }
    }

    pub(super) fn dispatch_active_page_key(&mut self, key: event::KeyEvent) -> Input {
        if !self.is_direct_core()
            && self.active_core().is_none()
            && !matches!(self.page, PROFILES | SETTINGS)
            && key.modifiers.is_empty()
        {
            match key.code {
                KeyCode::Char('n') => {
                    self.wizard.open_for(None);
                    return Input::Idle;
                }
                KeyCode::Char('i') => {
                    self.prompt(Prompt::Import);
                    return Input::Idle;
                }
                _ => {}
            }
        }
        match self.page {
            OVERVIEW => self.key_page_overview(key),
            PROXIES => self.key_page_proxies(key),
            CONNECTIONS => self.key_page_connections(key),
            DNS => self.key_page_dns(key),
            RULES => self.key_page_rules(key),
            PROFILES => self.key_page_profiles(key),
            LOGS => self.pages_logs_key(key).unwrap_or(Input::Idle),
            MONITOR => self.key_page_monitor(key),
            DIAGNOSTICS => self.key_page_diagnostics(key),
            SETTINGS => self.key_page_settings(key),
            _ => Input::Idle,
        }
    }
}
