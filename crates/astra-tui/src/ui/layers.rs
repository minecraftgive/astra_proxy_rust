//! Simplified modal and in-page layer stack (DESIGN.md §2.1):
//! `Help > Palette > Dialog (Confirm/Prompt/NodeTransfer) > Sheet (Wizard/ChainEditor/HistoryPicker/Explanation/Editor) > Drawer (Tasks/TuiLog) > Page`
use super::commands::{shortcut, Id};
use super::shell::{LOGS, PROXIES, RULES};
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Layer {
    Help,
    Palette,
    Confirm,
    NodeTransfer,
    Prompt,
    Wizard,
    ChainEditor,
    HistoryPicker,
    Explanation,
    Editor,
    Tasks,
    TuiLog,
    LogViewer,
}

#[derive(Clone)]
pub(super) enum Handled {
    Consumed(Input),
    Close,
    Pass,
}

impl Ui {
    fn inline_editor_active(&self) -> bool {
        if self.editor.is_some() {
            return true;
        }
        if self.page == PROXIES
            && self.proxies.subview == crate::client::proxies::ProxiesSubview::Nodes
            && self.node_editor.is_some()
        {
            return true;
        }
        if self.page == RULES
            && ((self.rules.subview == crate::client::rules::RulesSubview::Toml
                && self.rule_editor.is_some())
                || self.rule_editor.as_ref().is_some_and(|e| !e.browsing()))
        {
            return true;
        }
        false
    }

    /// Returns the active top-most layer in strict modal precedence order (DESIGN.md §2.1).
    pub(super) fn top_layer(&self) -> Option<Layer> {
        if self.help_scroll.is_some() {
            Some(Layer::Help)
        } else if self.palette.is_some() {
            Some(Layer::Palette)
        } else if self.prompt.as_ref().is_some_and(Prompt::confirmation) {
            Some(Layer::Confirm)
        } else if self.prompt.as_ref().is_some_and(Prompt::picker) {
            Some(Layer::NodeTransfer)
        } else if self.prompt.is_some() {
            Some(Layer::Prompt)
        } else if self.wizard.open {
            Some(Layer::Wizard)
        } else if self.proxies.chain_editor.open {
            Some(Layer::ChainEditor)
        } else if self.persistent_rollback.picker_open {
            Some(Layer::HistoryPicker)
        } else if self.overlays.explanation.is_some() {
            Some(Layer::Explanation)
        } else if self.inline_editor_active() {
            Some(Layer::Editor)
        } else if self.client.tasks.showing_details() {
            Some(Layer::Tasks)
        } else if self.tui_viewer.is_some() {
            Some(Layer::TuiLog)
        } else if self.page == LOGS && self.viewer.is_some() {
            Some(Layer::LogViewer)
        } else {
            None
        }
    }

    pub(super) fn close_layer(&mut self, layer: Layer) {
        match layer {
            Layer::Help => self.set_help_scroll(None),
            Layer::Palette => self.palette = None,
            Layer::Confirm | Layer::Prompt | Layer::NodeTransfer => {
                self.prompt = None;
                self.prompt_error = None;
                self.remedy_detail_open = false;
                self.confirm_focus = 0;
            }
            Layer::Wizard => self.wizard.skip(),
            Layer::ChainEditor => self.proxies.chain_editor.close(),
            Layer::HistoryPicker => self.persistent_rollback.picker_open = false,
            Layer::Explanation => self.overlays.explanation = None,
            Layer::Editor => {
                if self.editor.is_some() {
                    self.client
                        .editor_action(crate::client::intents::EditorAction::Suspend);
                    if self.page == shell::PROFILES {
                        self.profiles.subview =
                            crate::client::profiles::ProfilesSubview::Summary;
                    }
                } else if self.page == PROXIES {
                    self.proxies.subview = crate::client::proxies::ProxiesSubview::Groups;
                } else if self.page == RULES {
                    self.rules.subview = crate::client::rules::RulesSubview::Rules;
                }
            }
            Layer::Tasks => self.client.tasks.details = None,
            Layer::TuiLog => self.tui_viewer = None,
            Layer::LogViewer => self.close_viewer(),
        }
    }

    pub(super) fn key_with_layers(&mut self, mut key: event::KeyEvent) -> Input {
        let top = self.top_layer();
        // A second Ctrl-C inside QuitUnsaved exits immediately; first Ctrl-C runs Id::Quit.
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('c') {
            self.vim_g = false;
            if top == Some(Layer::Confirm) && matches!(self.prompt, Some(Prompt::QuitUnsaved)) {
                self.prompt = None;
                self.quit_confirmed = true;
                return Input::Quit;
            }
            return self.run_command(Id::Quit);
        }
        let field_secret_f2 = top == Some(Layer::Editor)
            && key.code == KeyCode::F(2)
            && key.modifiers.is_empty()
            && self
                .active_editor()
                .is_some_and(|e| matches!(e.form.mode, crate::editor::Mode::Field { .. }));
        if !field_secret_f2 {
            if let Some(id @ (Id::Help | Id::Palette | Id::Tasks | Id::Logs | Id::Monitor)) =
                shortcut(key)
            {
                self.vim_g = false;
                return self.run_command(id);
            }
        }
        let ui_vim_g_allowed = !matches!(
            top,
            Some(
                Layer::Editor
                    | Layer::LogViewer
                    | Layer::TuiLog
                    | Layer::Confirm
                    | Layer::Prompt
            )
        ) && !(top == Some(Layer::Palette)
            && self
                .palette
                .as_ref()
                .is_some_and(|p| p.focus == shell::PaletteFocus::Search))
            && !(top.is_none() && self.text_input_active());
        if ui_vim_g_allowed && key.code == KeyCode::Char('g') && key.modifiers.is_empty() {
            if std::mem::take(&mut self.vim_g) {
                key.code = KeyCode::Home;
            } else {
                self.vim_g = true;
                return Input::Idle;
            }
        } else {
            self.vim_g = false;
        }
        if let Some(layer) = top {
            match self.dispatch_layer(layer, key) {
                Handled::Consumed(input) => return input,
                Handled::Close => {
                    self.close_layer(layer);
                    return Input::Idle;
                }
                Handled::Pass => {}
            }
        }
        if let Some(input) = self.command_key(key) {
            return input;
        }
        self.dispatch_page_key(key)
    }

    fn dispatch_layer(&mut self, layer: Layer, key: event::KeyEvent) -> Handled {
        match layer {
            Layer::Help => self.key_help_layer(key),
            Layer::Palette => Handled::Consumed(self.palette_key(key)),
            Layer::Confirm => self.key_confirm(key),
            Layer::NodeTransfer => {
                Handled::Consumed(self.key_node_transfer(key).unwrap_or(Input::Idle))
            }
            Layer::Prompt => Handled::Consumed(self.key_text_prompt(key)),
            Layer::Wizard => self.key_wizard_layer(key),
            Layer::ChainEditor => self.key_chain_editor_layer(key),
            Layer::HistoryPicker => self.key_history_picker_layer(key),
            Layer::Explanation => self.key_explanation_layer(key),
            Layer::Editor => self.key_editor_layer(key),
            Layer::Tasks => self.key_tasks_layer(key),
            Layer::TuiLog => self.key_tui_log_layer(key),
            Layer::LogViewer => self.key_log_viewer_layer(key),
        }
    }

    fn key_help_layer(&mut self, key: event::KeyEvent) -> Handled {
        let Some(scroll) = &mut self.help_scroll else {
            return Handled::Pass;
        };
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        match key.code {
            KeyCode::Esc | KeyCode::Char('?' | 'q') => return Handled::Close,
            KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
            KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
            KeyCode::PageDown => *scroll = scroll.saturating_add(10),
            KeyCode::Char('d') if ctrl => *scroll = scroll.saturating_add(10),
            KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
            KeyCode::Char('u') if ctrl => *scroll = scroll.saturating_sub(10),
            KeyCode::Home => *scroll = 0,
            _ => {}
        }
        Handled::Consumed(Input::Idle)
    }

    fn key_tasks_layer(&mut self, key: event::KeyEvent) -> Handled {
        let viewport = self.task_view.viewport_height.get();
        let max_scroll = self.task_view.content_height.get().saturating_sub(viewport);
        let Some(scroll) = &mut self.client.tasks.details else {
            return Handled::Pass;
        };
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        match key.code {
            KeyCode::Esc => return Handled::Close,
            KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1).min(max_scroll),
            KeyCode::PageUp => *scroll = scroll.saturating_sub(viewport.max(1)),
            KeyCode::Char('u') if ctrl => *scroll = scroll.saturating_sub(viewport.max(1)),
            KeyCode::PageDown => {
                *scroll = scroll.saturating_add(viewport.max(1)).min(max_scroll)
            }
            KeyCode::Char('d') if ctrl => {
                *scroll = scroll.saturating_add(viewport.max(1)).min(max_scroll)
            }
            KeyCode::Home => *scroll = 0,
            KeyCode::End | KeyCode::Char('G') => *scroll = max_scroll,
            _ => {}
        }
        Handled::Consumed(Input::Idle)
    }

    fn key_tui_log_layer(&mut self, key: event::KeyEvent) -> Handled {
        let Some(viewer) = &mut self.tui_viewer else {
            return Handled::Pass;
        };
        match viewer.key(key) {
            logs::Command::Close => return Handled::Close,
            logs::Command::Reconnect => {
                return Handled::Consumed(Input::Run(Action::Logs("@tui".into()), None));
            }
            command @ logs::Command::Session(_) => {
                return Handled::Consumed(self.client.frontend_log_command(command));
            }
            _ => {}
        }
        Handled::Consumed(Input::Idle)
    }

    fn key_explanation_layer(&mut self, key: event::KeyEvent) -> Handled {
        let Some(view) = &mut self.overlays.explanation else {
            return Handled::Pass;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return Handled::Close,
            KeyCode::Up | KeyCode::Char('k') => view.scroll = view.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => view.scroll = view.scroll.saturating_add(1),
            KeyCode::PageUp => view.scroll = view.scroll.saturating_sub(10),
            KeyCode::PageDown => view.scroll = view.scroll.saturating_add(10),
            _ => {}
        }
        Handled::Consumed(Input::Idle)
    }

    fn key_editor_layer(&mut self, key: event::KeyEvent) -> Handled {
        if let Some(id) = shortcut(key) {
            if matches!(
                id,
                Id::Save
                    | Id::Undo
                    | Id::Redo
                    | Id::Import
                    | Id::ExternalEditor
                    | Id::ReadExternal
                    | Id::Discard
                    | Id::OverwriteConflict
                    | Id::CopyTerminal
            ) {
                return Handled::Consumed(self.run_command(id));
            }
        }
        if key.code == KeyCode::Esc
            && key.modifiers.is_empty()
            && self.active_editor().is_some_and(Editor::browsing)
        {
            return Handled::Close;
        }
        if self.active_editor().is_some_and(Editor::browsing) && self.can_switch_page() {
            if let Some(input) = self.page_key(key) {
                return Handled::Consumed(input);
            }
        }
        Handled::Consumed(self.key_editor_focus(key))
    }

    fn key_log_viewer_layer(&mut self, key: event::KeyEvent) -> Handled {
        if let Some(input) = self.viewer_page_key(key) {
            return Handled::Consumed(input);
        }
        if self.viewer.as_ref().is_some_and(logs::Viewer::browsing) {
            if let Some(input) = self.pages_logs_key(key) {
                return Handled::Consumed(input);
            }
        }
        let Some(viewer) = self.viewer.as_mut() else {
            return Handled::Pass;
        };
        let command = viewer.key(key);
        if matches!(command, logs::Command::Close) {
            return Handled::Close;
        }
        Handled::Consumed(self.client.log_command(command))
    }

    fn dispatch_page_key(&mut self, key: event::KeyEvent) -> Input {
        if !self.text_input_active() && self.can_switch_page() {
            if let Some(input) = self.focus_key(key) {
                return input;
            }
            if let Some(input) = self.page_key(key) {
                return input;
            }
        }
        if key.code == KeyCode::Esc && key.modifiers.is_empty() && !self.text_input_active() {
            if self.clear_active_filter() {
                return Input::Idle;
            }
            if self.client.pane_focus == crate::client::navigation::PaneFocus::Right {
                self.client.pane_focus = crate::client::navigation::PaneFocus::Left;
                return Input::Idle;
            }
            self.client.toast = None;
            return Input::Idle;
        }
        self.dispatch_active_page_key(key)
    }

    fn clear_active_filter(&mut self) -> bool {
        match self.page {
            PROXIES if !self.proxies.filter.is_empty() => {
                self.proxies.filter.clear();
                true
            }
            shell::CONNECTIONS if !self.live_state.connection_filter.is_empty() => {
                self.live_state.connection_filter.clear();
                true
            }
            shell::DNS if !self.dns_state.filter.is_empty() => {
                self.dns_state.filter.clear();
                true
            }
            shell::PROFILES if !self.profiles.filter.is_empty() => {
                self.profiles.filter.clear();
                true
            }
            _ => false,
        }
    }
}
