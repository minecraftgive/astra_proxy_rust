//! Pane focus management (`Tab` / `Shift-Tab` / `h` / `l`) across all 10 pages (DESIGN.md §2.1).
use super::*;
use crate::client::navigation::PaneFocus;
use shell::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Region {
    #[default]
    Main,
    Secondary,
}

#[derive(Default)]
pub(super) struct Focus {
    pub(super) region: Region,
}

impl Ui {
    pub(super) fn modal_open(&self) -> bool {
        self.palette.is_some()
            || self.prompt.is_some()
            || self.wizard.open
            || self.proxies.chain_editor.open
            || self.persistent_rollback.picker_open
            || self.help_scroll.is_some()
            || self.overlays.explanation.is_some()
            || self.client.tasks.showing_details()
            || self.tui_viewer.is_some()
    }

    pub(super) fn is_pane_focused(&self, left: bool) -> bool {
        if self.modal_open() {
            return false;
        }
        let target = if left {
            PaneFocus::Left
        } else {
            PaneFocus::Right
        };
        self.client.pane_focus == target
    }

    /// Dual-pane focus switching (`Tab` / `BackTab` / `h` / `l`) when not in text input.
    pub(super) fn focus_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        if self.text_input_active() || self.modal_open() {
            return None;
        }
        let no_mod = key.modifiers.is_empty();
        // Pages that handle Left/Right / h/l themselves (Settings value cycling, Logs level chips).
        let self_horizontal = matches!(self.page, SETTINGS | LOGS);
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                self.client.toggle_pane_focus();
                self.focus.region = match self.client.pane_focus {
                    PaneFocus::Left => Region::Main,
                    PaneFocus::Right => Region::Secondary,
                };
                if self.page == PROXIES && self.client.pane_focus == PaneFocus::Right {
                    self.open_runtime_group();
                } else if self.page == PROXIES && self.client.pane_focus == PaneFocus::Left {
                    self.runtime_picker = None;
                }
                return Some(Input::Idle);
            }
            KeyCode::Char('h') | KeyCode::Left if no_mod && !self_horizontal => {
                self.client.pane_focus = PaneFocus::Left;
                self.focus.region = Region::Main;
                if self.page == PROXIES {
                    self.runtime_picker = None;
                }
                if self.page == RULES {
                    self.rule_sim_focus = false;
                }
                return Some(Input::Idle);
            }
            KeyCode::Char('l') | KeyCode::Right if no_mod && !self_horizontal => {
                self.client.pane_focus = PaneFocus::Right;
                self.focus.region = Region::Secondary;
                if self.page == PROXIES {
                    self.open_runtime_group();
                }
                return Some(Input::Idle);
            }
            _ => {}
        }
        None
    }

    pub(super) fn focus_label(&self) -> String {
        let right = self.client.pane_focus == PaneFocus::Right;
        let key = match self.page {
            OVERVIEW => "Overview",
            PROXIES => match self.proxies.subview {
                crate::client::proxies::ProxiesSubview::Groups => {
                    if right { "Members" } else { "Groups" }
                }
                crate::client::proxies::ProxiesSubview::Nodes => {
                    if right { "Nodes" } else { "Sources" }
                }
            },
            CONNECTIONS => {
                if right { "Detail" } else { "Connections" }
            }
            DNS => {
                if right { "Resolvers" } else { "DNS" }
            }
            RULES => {
                if right { "Route test" } else { "Rules" }
            }
            PROFILES => {
                if right { "Detail" } else { "Profiles" }
            }
            LOGS => "Logs",
            MONITOR => {
                if right { "Internals" } else { "Monitor" }
            }
            DIAGNOSTICS => {
                if right { "Detail" } else { "Diagnostics" }
            }
            SETTINGS => {
                if right { "Options" } else { "Settings" }
            }
            _ => "Overview",
        };
        t(key).to_owned()
    }
}
