//! Unified confirmation dialog keys and token-styled raised popup (DESIGN.md §0.5 & §4).
use super::layers::Handled;
use super::shell::Target;
use super::*;
use crate::kit::overlay::{render_dialog, DialogSpec};
use crate::kit::tokens::Role;

impl Ui {
    /// Handles confirmation dialogs: Cancel focused by default on destructive actions,
    /// `Tab`/`←`/`→`/`h`/`l` switches button focus, `y` confirms, `n`/`Esc` cancels.
    pub(super) fn key_confirm(&mut self, key: event::KeyEvent) -> Handled {
        let Some(prompt) = self.prompt.clone() else {
            return Handled::Pass;
        };
        if !prompt.confirmation() {
            return Handled::Pass;
        }
        match prompt {
            Prompt::QuitUnsaved => self.key_quit_unsaved(key),
            Prompt::OverwriteConflict { .. } => self.key_overwrite_conflict(key),
            Prompt::Remedy(_) | Prompt::ForceTakeover { .. } => {
                self.key_enter_confirm(key, matches!(prompt, Prompt::Remedy(_)))
            }
            _ => self.key_standard_confirm(key),
        }
    }

    fn key_enter_confirm(&mut self, key: event::KeyEvent, allow_detail: bool) -> Handled {
        if !key.modifiers.is_empty() && key.modifiers != KeyModifiers::SHIFT {
            return Handled::Consumed(Input::Idle);
        }
        let input = match key.code {
            KeyCode::Esc | KeyCode::Char('n' | 'N') => {
                self.prompt = None;
                self.remedy_detail_open = false;
                self.confirm_focus = 0;
                Input::Idle
            }
            KeyCode::Tab | KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l') => {
                self.confirm_focus = 1 - self.confirm_focus;
                Input::Idle
            }
            KeyCode::Char('y' | 'Y') => {
                self.remedy_detail_open = false;
                self.confirm_focus = 0;
                self.submit_prompt("yes".into())
            }
            KeyCode::Enter => {
                self.remedy_detail_open = false;
                self.confirm_focus = 0;
                self.submit_prompt("yes".into())
            }
            KeyCode::Char('d') if allow_detail => {
                self.remedy_detail_open = !self.remedy_detail_open;
                Input::Idle
            }
            _ => Input::Idle,
        };
        Handled::Consumed(input)
    }

    fn key_quit_unsaved(&mut self, key: event::KeyEvent) -> Handled {
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('c') {
            self.prompt = None;
            self.quit_confirmed = true;
            return Handled::Consumed(Input::Quit);
        }
        if !key.modifiers.is_empty() && key.modifiers != KeyModifiers::SHIFT {
            return Handled::Consumed(Input::Idle);
        }
        let input = match key.code {
            KeyCode::Esc => {
                self.prompt = None;
                self.confirm_focus = 0;
                Input::Idle
            }
            KeyCode::Tab | KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l') => {
                self.confirm_focus = 1 - self.confirm_focus;
                Input::Idle
            }
            KeyCode::Enter => {
                self.prompt = None;
                let foc = std::mem::take(&mut self.confirm_focus);
                if foc == 1 {
                    self.save_and_quit()
                } else {
                    Input::Idle
                }
            }
            KeyCode::Char('d' | 'D' | 'n' | 'N') => {
                self.prompt = None;
                self.confirm_focus = 0;
                self.quit_confirmed = true;
                Input::Quit
            }
            KeyCode::Char('y' | 'Y') => {
                self.prompt = None;
                self.confirm_focus = 0;
                self.save_and_quit()
            }
            _ => Input::Idle,
        };
        Handled::Consumed(input)
    }

    fn key_overwrite_conflict(&mut self, key: event::KeyEvent) -> Handled {
        if !key.modifiers.is_empty() && key.modifiers != KeyModifiers::SHIFT {
            return Handled::Consumed(Input::Idle);
        }
        let input = match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('n' | 'N') => {
                self.prompt = None;
                self.confirm_focus = 0;
                Input::Idle
            }
            KeyCode::Char('o' | 'O') => self.submit_prompt("yes".into()),
            KeyCode::Char('l' | 'L') => self.submit_prompt("reload".into()),
            _ => Input::Idle,
        };
        Handled::Consumed(input)
    }

    fn key_standard_confirm(&mut self, key: event::KeyEvent) -> Handled {
        if !key.modifiers.is_empty() && key.modifiers != KeyModifiers::SHIFT {
            return Handled::Consumed(Input::Idle);
        }
        let input = match key.code {
            KeyCode::Esc | KeyCode::Char('n' | 'N') => {
                self.prompt = None;
                self.confirm_focus = 0;
                Input::Idle
            }
            KeyCode::Tab | KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l') => {
                self.confirm_focus = 1 - self.confirm_focus;
                Input::Idle
            }
            KeyCode::Enter => {
                let foc = std::mem::take(&mut self.confirm_focus);
                if foc == 1 {
                    self.submit_prompt("yes".into())
                } else {
                    self.prompt = None;
                    Input::Idle
                }
            }
            KeyCode::Char('y' | 'Y') => {
                self.confirm_focus = 0;
                self.submit_prompt("yes".into())
            }
            _ => Input::Idle,
        };
        Handled::Consumed(input)
    }

    pub(super) fn save_next_dirty_draft(&mut self) -> Result<Option<Action>> {
        self.client.remember_draft();
        if let Some(draft) = self.drafts.values_mut().find(|d| d.editor.is_dirty()) {
            let text = draft.editor.prepare_save()?;
            return Ok(Some(Action::Save {
                name: draft.editor.name.clone(),
                original: draft.editor.original.clone(),
                text,
            }));
        }
        if let Some(draft) = self
            .node_drafts
            .values_mut()
            .find(|d| d.editor.is_dirty())
        {
            let text = draft.editor.prepare_save()?;
            let name = draft.editor.name.clone();
            let path = draft.editor.source_path.clone();
            let original = draft.editor.original_for_save();
            return Ok(Some(Action::SaveNodes {
                name,
                path,
                original,
                text,
            }));
        }
        if let Some(draft) = self
            .routing_drafts
            .values_mut()
            .find(|d| d.editor.is_dirty())
        {
            let text = draft.editor.prepare_save()?;
            return Ok(Some(Action::SaveRouting {
                name: draft.editor.name.clone(),
                original: draft.editor.original.clone(),
                text,
            }));
        }
        Ok(None)
    }

    fn save_and_quit(&mut self) -> Input {
        match self.save_next_dirty_draft() {
            Ok(Some(action)) => {
                self.quit_after_save = true;
                Input::Run(action, None)
            }
            Ok(None) => {
                self.quit_confirmed = true;
                Input::Quit
            }
            Err(error) => {
                self.notify_error(format!("{error:#}"));
                Input::Idle
            }
        }
    }

    pub(super) fn render_confirm_popup(&self, f: &mut Frame<'_>) {
        let Some(prompt) = self.prompt.as_ref().filter(|p| p.confirmation()) else {
            return;
        };
        let (tone, destructive, confirm_label, body, footer) = match prompt {
            Prompt::Remove(name) => (
                Role::Danger,
                true,
                t("Remove"),
                tr!(
                    "Remove profile \"{}\" from list? Configuration file on disk is kept.",
                    name
                ),
                "y confirm · n/Esc cancel",
            ),
            Prompt::Shutdown => (
                Role::Danger,
                true,
                t("Stop all"),
                t("All running cores will be stopped and disconnected.").to_owned(),
                "y confirm · n/Esc cancel",
            ),
            Prompt::CloseAll { name, .. } => {
                let count = self.live().map_or(0, |s| s.active.max(s.connections.len()));
                (
                    Role::Danger,
                    true,
                    t("Close all"),
                    tr!("Close {} active connections on \"{}\"?", count, name),
                    "y confirm · n/Esc cancel",
                )
            }
            Prompt::StopActive {
                name,
                active_connections,
            } => (
                Role::Danger,
                true,
                t("Stop"),
                tr!(
                    "Stop \"{}\"? {} active connections will be dropped.",
                    name,
                    active_connections
                ),
                "y confirm · n/Esc cancel",
            ),
            Prompt::Discard => (
                Role::Warning,
                true,
                t("Discard"),
                t("Unsaved draft edits will be permanently lost.").to_owned(),
                "y discard · n/Esc cancel",
            ),
            Prompt::QuitUnsaved => (
                Role::Warning,
                true,
                t("Save & quit"),
                t("You have unsaved configuration drafts. Save before leaving?").to_owned(),
                "y save & quit · d discard & quit · Esc cancel",
            ),
            Prompt::OverwriteConflict { .. } => (
                Role::Danger,
                true,
                t("Overwrite"),
                t("The file changed on disk since you opened it.").to_owned(),
                "o overwrite · l reload disk · Esc cancel",
            ),
            Prompt::ForceStart(name) => (
                Role::Warning,
                true,
                t("Force start"),
                tr!("Replace stale session and force start \"{}\"?", name),
                "y confirm · n/Esc cancel",
            ),
            Prompt::ForceTakeover { instance, .. } => (
                Role::Warning,
                true,
                t("Take over"),
                tr!("Take over stale session and start \"{}\"?", instance),
                "Enter/y confirm · n/Esc cancel",
            ),
            Prompt::DetachNodeFile { label, .. } => (
                Role::Warning,
                true,
                t("Detach"),
                tr!("Detach external node file \"{}\" from profile?", label),
                "y confirm · n/Esc cancel",
            ),
            Prompt::ElevateTun { name, .. } => (
                Role::Warning,
                false,
                t("Elevate"),
                tr!("Grant administrator privileges to enable TUN on \"{}\"?", name),
                "y confirm · n/Esc cancel",
            ),
            Prompt::ImportConfirm { notices, .. } => (
                Role::Warning,
                false,
                t("Replace"),
                if notices.is_empty() {
                    t("Replace current draft with imported content?").to_owned()
                } else {
                    notices.clone()
                },
                "y confirm · n/Esc cancel",
            ),
            Prompt::Remedy(remedy) => (
                Role::Warning,
                false,
                t("Apply"),
                format!("{remedy:?}"),
                "Enter/y apply · n/Esc cancel",
            ),
            _ => (
                Role::Warning,
                false,
                t("Confirm"),
                prompt.title().to_owned(),
                "y confirm · n/Esc cancel",
            ),
        };
        let spec = DialogSpec {
            title: prompt.title(),
            body: &body,
            tone,
            cancel_label: t("Cancel"),
            confirm_label,
            focus: self.confirm_focus,
            footer_hints: t(footer),
            destructive,
        };
        let (cancel_rect, confirm_rect) = render_dialog(f, f.area(), &spec);
        self.hits.borrow_mut().clear();
        self.hit(cancel_rect, Target::DialogCancel);
        self.hit(confirm_rect, Target::DialogConfirm);
    }
}
