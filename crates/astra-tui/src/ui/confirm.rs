//! Unified confirmation prompt keys and popup rendering.
use super::layers::Handled;
use super::*;

impl Ui {
    /// Handles 1-keystroke confirmations; `Enter` always performs safe cancel.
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
            Prompt::Remedy(_) | Prompt::ForceTakeover { .. } => self.key_enter_confirm(key, matches!(prompt, Prompt::Remedy(_))),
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
                Input::Idle
            }
            KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
                self.remedy_detail_open = false;
                self.submit_prompt("yes".into())
            }
            KeyCode::Char('d') if allow_detail => {
                self.remedy_detail_open = !self.remedy_detail_open;
                Input::Idle
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll = self.scroll.saturating_sub(1);
                Input::Idle
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll = self.scroll.saturating_add(1);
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
            KeyCode::Esc | KeyCode::Enter => {
                self.prompt = None;
                Input::Idle
            }
            KeyCode::Char('d' | 'D' | 'n' | 'N') => {
                self.prompt = None;
                self.quit_confirmed = true;
                Input::Quit
            }
            KeyCode::Char('y' | 'Y') => {
                self.prompt = None;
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
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('n' | 'N') => {
                self.prompt = None;
                Input::Idle
            }
            KeyCode::Char('y' | 'Y') => self.submit_prompt("yes".into()),
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll = self.scroll.saturating_sub(1);
                Input::Idle
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll = self.scroll.saturating_add(1);
                Input::Idle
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
                self.quit_after_save = false;
                self.quit_confirmed = true;
                Input::Quit
            }
            Err(error) => {
                self.quit_after_save = false;
                self.notify_error(format!("{error:#}"));
                Input::Idle
            }
        }
    }

    pub(super) fn confirm_footer(prompt: &Prompt) -> String {
        match prompt {
            Prompt::OverwriteConflict { .. } => {
                t("o overwrite · l reload · n / Esc cancel").to_owned()
            }
            Prompt::QuitUnsaved => {
                t("y save & quit · d / n discard & quit · Esc cancel").to_owned()
            }
            Prompt::Remedy(Remedy::ReallocatePort { suggested_port, .. }) => {
                format!("Enter 改用空闲端口 {suggested_port} 并连接 · d 查看详情 · Esc 取消")
            }
            Prompt::Remedy(_) => "Enter 确认执行 · d 查看详情 · Esc 取消".to_owned(),
            Prompt::ForceTakeover { .. } => "Enter 清理状态并启动 · Esc 取消".to_owned(),
            Prompt::Remove(_) => "y 确认移除 · Esc 取消".to_owned(),
            _ => t("y confirm · n / Esc cancel").to_owned(),
        }
    }

    pub(super) fn render_confirm_popup(&self, f: &mut Frame<'_>) {
        let Some(prompt) = self.prompt.as_ref().filter(|p| p.confirmation()) else {
            return;
        };
        let tone = match prompt {
            Prompt::Remove(_)
            | Prompt::CloseAll { .. }
            | Prompt::Shutdown
            | Prompt::Discard
            | Prompt::QuitUnsaved => crate::kit::theme::Tone::Danger,
            _ => crate::kit::theme::Tone::Warning,
        };
        let mut body = match prompt {
            Prompt::ImportConfirm { notices, .. } => notices.clone(),
            Prompt::ForceStart(_) => prompt.body().unwrap_or_default(),
            Prompt::OverwriteConflict { .. } => {
                t("The configuration changed on disk since this draft was opened.\no overwrite disk with draft · l reload from disk · n / Esc cancel").into()
            }
            Prompt::QuitUnsaved => {
                t("You have unsaved configuration drafts.\ny save and quit · d / n discard and quit · Esc cancel").into()
            }
            _ => prompt.body().unwrap_or_default(),
        };
        if matches!(prompt, Prompt::Remedy(_)) && self.remedy_detail_open {
            body.push_str("\n\n安全边界: 仅重分配本地空闲端口，严禁越权终止外部第三方进程 PID。");
        }
        let title = match prompt {
            Prompt::ImportConfirm { .. } => t("Replace editor draft?"),
            Prompt::ForceStart(_) => t("Force start and replace previous sessions?"),
            Prompt::OverwriteConflict { .. } => t("File changed on disk"),
            Prompt::QuitUnsaved => t("Unsaved changes"),
            _ => prompt.title(),
        };
        let area = f.area();
        let title_text = format!(" {title} ");
        let bottom = Self::confirm_footer(prompt);
        let body_width = body.lines().map(crate::kit::text::width).max().unwrap_or(0);
        let content_width = crate::kit::text::width(&title_text)
            .max(crate::kit::text::width(&bottom) + 2)
            .max(body_width + 2)
            .min(u16::MAX as usize) as u16;
        let preview_width = area
            .width
            .saturating_sub(4)
            .min(content_width.saturating_add(4).clamp(28, 76))
            .max(1)
            .min(area.width);
        let text_width = preview_width.saturating_sub(4).max(1);
        let content_height = if body.is_empty() {
            1
        } else {
            (Paragraph::new(body.as_str())
                .wrap(Wrap { trim: false })
                .line_count(text_width) as u16)
                .clamp(1, 17)
        };
        let popup = crate::kit::layout::popup(
            area,
            content_width,
            content_height,
            crate::kit::layout::Anchor::Center,
        );
        let mut bottom_spans = vec![Span::raw(" ")];
        bottom_spans.extend(crate::theme::key_hints_fit(
            &bottom,
            popup.width.saturating_sub(4) as usize,
            t("F1 more"),
        ));
        bottom_spans.push(Span::raw(" "));
        crate::kit::layout::clear_popup(f, popup);
        let inner = crate::kit::Panel::new(title_text)
            .focused(true)
            .tone(tone)
            .hints(Line::from(bottom_spans))
            .render(f, popup);
        if !body.is_empty() && inner.width > 0 && inner.height > 0 {
            let target = if inner.width > 2 {
                inner.inner(ratatui::layout::Margin::new(1, 0))
            } else {
                inner
            };
            f.render_widget(
                Paragraph::new(body)
                    .wrap(Wrap { trim: false })
                    .scroll((self.scroll, 0)),
                target,
            );
        }
    }
}
