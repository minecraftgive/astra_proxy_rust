//! Global command dispatch and shortcut handling (DESIGN.md §2.2).
use super::*;
use crate::client::layout::PageId;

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
            || (self.page == shell::CONNECTIONS && self.live_state.connection_filtering)
            || (self.page == shell::DNS
                && (self.dns_state.filtering
                    || self.dns_state.query_open
                    || self.dns_state.fakeip_editing))
            || (self.page == shell::RULES && self.rule_sim_focus)
            || (self.page == shell::PROFILES && self.profiles.filtering)
            || self.editor.as_ref().is_some_and(Editor::accepts_text_input)
            || (self.page == shell::PROXIES
                && self.proxies.subview == crate::client::proxies::ProxiesSubview::Nodes
                && self
                    .node_editor
                    .as_ref()
                    .is_some_and(Editor::accepts_text_input))
            || (self.page == shell::RULES
                && self.rules.subview == crate::client::rules::RulesSubview::Toml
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

    #[allow(dead_code)]
    pub(super) fn repeat_text_input_active(&self) -> bool {
        if self.client.tasks.showing_details() || self.help_scroll.is_some() {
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
                // F7 jumps to Logs page with TUI log source (DESIGN.md §2.2).
                self.close_replaceable_overlays();
                self.log_source_override = Some("@tui".into());
                return self.open_logs("@tui".into());
            }
            Id::Monitor => {
                // F9 jumps to Monitor page (DESIGN.md §1.2 & §2.2).
                self.close_replaceable_overlays();
                return self.navigate_top_page_ui(PageId::Monitor);
            }
            Id::Settings => {
                self.close_replaceable_overlays();
                return self.navigate_top_page_ui(PageId::Settings);
            }
            Id::CreateCore => {
                self.prompt(Prompt::AddName);
            }
            Id::ConnectDirect => {
                self.prompt(Prompt::DirectCoreSocket);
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
                    && self.client.preferences.confirm_quit_drafts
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
    }

    pub(super) fn command_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        if ctrl && key.code == KeyCode::Char('c') {
            return Some(self.run_command(Id::Quit));
        }
        if let Some(id @ (Id::Help | Id::Palette | Id::Tasks | Id::Logs | Id::Monitor)) =
            shortcut(key)
        {
            return Some(self.run_command(id));
        }
        if self.palette.is_some()
            || self.help_scroll.is_some()
            || self.client.tasks.showing_details()
            || self.tui_viewer.is_some()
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
        if self.text_input_active() || self.overlays.explanation.is_some() {
            return None;
        }
        if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) {
            match key.code {
                KeyCode::Char(':') => {
                    return Some(self.run_command(Id::Palette));
                }
                KeyCode::Char('?') => {
                    return Some(self.run_command(Id::Help));
                }
                KeyCode::Char('q') => {
                    return Some(self.run_command(Id::Quit));
                }
                KeyCode::Char('R') => {
                    return Some(self.run_command(Id::Restart));
                }
                KeyCode::Char('H') if !self.is_direct_core() => {
                    return Some(self.run_command(Id::History));
                }
                _ => {}
            }
        }
        None
    }
}
