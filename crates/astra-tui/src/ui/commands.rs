//! Shared global command descriptions, dispatch, palette and help bindings.
use super::*;

pub use crate::client::commands::*;

impl Ui {
    pub(super) fn text_input_active(&self) -> bool {
        self.prompt
            .as_ref()
            .is_some_and(|p| !p.confirmation() && !p.picker())
            || (self.wizard.open
                && self.wizard.step == crate::client::wizard::WizardStep::ImportSource
                && self.wizard.method != crate::client::wizard::WizardImportMethod::SkipManual)
            || (self.page == shell::PROXIES && self.proxies.filtering)
            || (self.page == shell::PROFILES && self.profiles.filtering)
            || (self.page == shell::RULES && self.rule_sim_focus)
            || (self.page == shell::ACTIVITY
                && ((self.activity.subview
                    == crate::client::activity::ActivitySubview::Connections
                    && self.live_state.connection_filtering)
                    || (self.activity.subview == crate::client::activity::ActivitySubview::Dns
                        && (self.dns_state.filtering || self.dns_state.query_open))))
            || self.editor.as_ref().is_some_and(Editor::accepts_text_input)
            || ((self.page == shell::PROXIES
                && self.proxies.subview == crate::client::proxies::ProxiesSubview::Sources)
                && self
                    .node_editor
                    .as_ref()
                    .is_some_and(Editor::accepts_text_input))
            || ((self.page == shell::RULES
                && self.rules.subview == crate::client::rules::RulesSubview::Toml)
                && self
                    .rule_editor
                    .as_ref()
                    .is_some_and(Editor::accepts_text_input))
            || self
                .viewer
                .as_ref()
                .is_some_and(logs::Viewer::accepts_text_input)
            || self.palette.is_some()
    }

    pub(super) fn repeat_text_input_active(&self) -> bool {
        if self.overlays.monitor.is_some()
            || self.client.tasks.showing_details()
            || self.help_scroll.is_some()
        {
            return false;
        }
        if let Some(viewer) = &self.tui_viewer {
            return viewer.accepts_text_input();
        }
        if self.palette.is_some() {
            return true;
        }
        if let Some(prompt) = &self.prompt {
            return !prompt.confirmation() && !prompt.picker();
        }
        self.text_input_active()
            || self.active_editor().is_some_and(Editor::accepts_text_input)
            || self
                .viewer
                .as_ref()
                .is_some_and(logs::Viewer::accepts_text_input)
    }

    pub(super) fn run_command(&mut self, id: Id) -> Input {
        if let Some(reason) = self.command_available(id) {
            self.message = t(reason).into();
            return Input::Idle;
        }
        match id {
            Id::Palette => {
                let was_open = self.palette.is_some();
                self.close_replaceable_overlays();
                if !was_open {
                    self.palette = Some(shell::Palette::default());
                }
            }
            Id::Help => {
                let was_open = self.help_scroll.is_some();
                self.close_replaceable_overlays();
                self.set_help_scroll((!was_open).then_some(0));
            }
            Id::Tasks => {
                let was_open = self.client.tasks.showing_details();
                self.close_replaceable_overlays();
                self.client.tasks.details = (!was_open).then_some(0);
            }
            Id::Logs => {
                let was_open = self.tui_viewer.is_some();
                self.close_replaceable_overlays();
                if !was_open {
                    return Input::Run(Action::Logs("@tui".into()), None);
                }
            }
            Id::Monitor => {
                let was_open = self.overlays.monitor.is_some();
                self.close_replaceable_overlays();
                if !was_open {
                    self.client.open_monitor();
                }
            }
            Id::Settings => {
                self.close_replaceable_overlays();
                return self.navigate_top_page(crate::client::layout::PageId::Settings);
            }
            Id::CreateCore => {
                self.prompt(Prompt::AddName);
            }
            Id::Restart => {
                return if self.page == shell::PROFILES {
                    self.operation(Operation::Restart)
                } else {
                    self.active_operation(Operation::Restart)
                };
            }
            Id::Quit => {
                self.client.remember_draft();
                if !self.quit_confirmed
                    && self.has_unsaved_drafts()
                    && !matches!(self.prompt, Some(Prompt::QuitUnsaved))
                {
                    self.prompt(Prompt::QuitUnsaved);
                } else {
                    return Input::Quit;
                }
            }
            Id::CopyTerminal => return self.copy_terminal_commands(),
            _ => {
                let previous = self.client.preferences.clone();
                let input = self.client.run_command(id);
                self.apply_preferences(Some(&previous));
                return input;
            }
        }
        Input::Idle
    }

    fn close_replaceable_overlays(&mut self) {
        self.overlays.overlay_epoch = self.overlays.overlay_epoch.wrapping_add(1);
        self.palette = None;
        self.set_help_scroll(None);
        self.client.tasks.details = None;
        self.tui_viewer = None;
        self.overlays.monitor = None;
    }

    pub(super) fn command_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        if ctrl && key.code == KeyCode::Char('c') {
            return Some(self.run_command(Id::Quit));
        }
        if key.code == KeyCode::F(2)
            && key.modifiers.is_empty()
            && self.palette.is_none()
            && self.help_scroll.is_none()
            && !self.client.tasks.showing_details()
            && self.tui_viewer.is_none()
            && self.overlays.monitor.is_none()
            && self.prompt.is_none()
            && self
                .active_editor()
                .is_some_and(|e| matches!(e.form.mode, crate::editor::Mode::Field { .. }))
        {
            return None;
        }
        if let Some(id @ (Id::Help | Id::Palette | Id::Tasks | Id::Logs | Id::Monitor)) =
            shortcut(key)
        {
            return Some(self.run_command(id));
        }
        // Only global view commands cross overlays. Editing shortcuts belong to
        // the visible editor, never a draft underneath a palette or task drawer.
        if self.palette.is_some()
            || self.help_scroll.is_some()
            || self.client.tasks.showing_details()
            || self.tui_viewer.is_some()
            || self.overlays.monitor.is_some()
            || self
                .prompt
                .as_ref()
                .is_some_and(|prompt| prompt.confirmation() || prompt.picker())
        {
            return None;
        }
        if let Some(id) = shortcut(key) {
            return Some(self.run_command(id));
        }
        if self.text_input_active()
            || self.overlays.diagnostics.is_some()
            || self.overlays.explanation.is_some()
        {
            return None;
        }
        if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) {
            match key.code {
                KeyCode::Char(c @ '1'..='6') => {
                    self.suspend_editor();
                    self.focus = Default::default();
                    return Some(self.navigate_number_key((c as u8 - b'1') as usize));
                }
                KeyCode::Char(',') => {
                    self.suspend_editor();
                    self.focus = Default::default();
                    return Some(self.navigate_top_page(crate::client::layout::PageId::Settings));
                }
                KeyCode::Char('q') => return Some(self.run_command(Id::Quit)),
                KeyCode::Char('Q') => return Some(self.run_command(Id::Shutdown)),
                KeyCode::Char('u') => return Some(self.run_command(Id::TransientUndo)),
                KeyCode::Char('H') if self.page == shell::RULES => {
                    return Some(self.run_command(Id::History));
                }
                KeyCode::Char('?') => return Some(self.run_command(Id::Help)),
                KeyCode::Char(':') => return Some(self.run_command(Id::Palette)),
                _ => {}
            }
        }
        None
    }
}

#[cfg(test)]
#[path = "../test/ui_commands_test.rs"]
mod tests;
