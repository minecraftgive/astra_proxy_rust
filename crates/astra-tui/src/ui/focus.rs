//! Dual-pane focus management (`Tab` / `h` / `l`) and active/inactive border styling.
use super::*;
use crate::client::navigation::PaneFocus;
use shell::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Region {
    #[default]
    Main,
    Secondary,
    Controls,
    Tasks,
}
#[derive(Default)]
pub(super) struct Focus {
    pub(super) region: Region,
    pub(super) cursor: usize,
}
impl Region {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Main => "Left Pane",
            Self::Secondary => "Right Pane",
            Self::Controls => "Controls",
            Self::Tasks => "Tasks",
        }
    }
}
impl Ui {
    pub(super) fn modal_open(&self) -> bool {
        self.palette.is_some()
            || self.prompt.is_some()
            || self.wizard.open
            || self.proxies.chain_editor.open
            || self.persistent_rollback.picker_open
            || self.help_scroll.is_some()
            || self.overlays.monitor.is_some()
            || self.overlays.diagnostics.is_some()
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

    pub(super) fn pane_card(&self, title: &str, left: bool) -> Block<'static> {
        crate::kit::Panel::pane(title, self.is_pane_focused(left)).block()
    }

    pub(super) fn pane_card_with_hints(
        &self,
        title: &str,
        left: bool,
        hints: Line<'static>,
    ) -> Block<'static> {
        crate::kit::Panel::pane(title, self.is_pane_focused(left))
            .hints(hints)
            .block()
    }

    fn region_focused(&self, region: Region) -> bool {
        !self.modal_open()
            && match region {
                Region::Main => self.client.pane_focus == PaneFocus::Left,
                Region::Secondary => self.client.pane_focus == PaneFocus::Right,
                other => self.focus.region == other,
            }
    }

    pub(super) fn focus_border(&self, region: Region, fallback: Color) -> Style {
        Style::default().fg(if self.region_focused(region) {
            crate::kit::theme::FOCUS
        } else {
            fallback
        })
    }

    pub(super) fn focused_card(&self, title: &str, region: Region) -> Block<'static> {
        let focused = self.region_focused(region);
        let label = if title.is_empty() {
            String::new()
        } else {
            t(title).to_owned()
        };
        crate::kit::Panel::pane(&label, focused).block()
    }

    /// Strict dual-pane focus switching (`Tab` / `BackTab` / `h` / `l`) when not in text input.
    pub(super) fn focus_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        if self.text_input_active() || self.modal_open() {
            return None;
        }
        let no_mod = key.modifiers.is_empty();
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
            KeyCode::Char('h') if no_mod => {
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
            KeyCode::Char('l') if no_mod => {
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
        let en = crate::i18n::language() == crate::i18n::Language::English;
        match self.client.pane_focus {
            PaneFocus::Left => if en { "Left Pane" } else { "左侧分栏" }.into(),
            PaneFocus::Right => if en { "Right Pane" } else { "右侧分栏" }.into(),
        }
    }
}
