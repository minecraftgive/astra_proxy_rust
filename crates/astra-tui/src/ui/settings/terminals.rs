//! Terminal picker key mapping and rendering.
use super::*;
impl Ui {
    pub(super) fn terminal_picker_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        if !(ctrl && matches!(key.code, KeyCode::Char('d' | 'u')))
            && key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        let choices = self.terminal_choices();
        let current = choices
            .iter()
            .position(|choice| Some(&choice.id) == self.terminals.picker.as_ref())
            .unwrap_or(0);
        let index = match key.code {
            KeyCode::Esc => {
                self.terminals.picker = None;
                return Some(Input::Idle);
            }
            KeyCode::Up | KeyCode::Char('k') => current.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => (current + 1).min(choices.len() - 1),
            KeyCode::Char('u') if ctrl => current.saturating_sub(8),
            KeyCode::Char('d') if ctrl => (current + 8).min(choices.len() - 1),
            KeyCode::Home => 0,
            KeyCode::End | KeyCode::Char('G') => choices.len() - 1,
            KeyCode::Enter | KeyCode::Char(' ') => {
                self.choose_terminal(current);
                return Some(Input::Idle);
            }
            KeyCode::Char('r') => {
                self.request_terminal_scan();
                return Some(Input::Idle);
            }
            _ => return Some(Input::Idle),
        };
        self.terminals.picker = Some(choices[index].id.clone());
        Some(Input::Idle)
    }

    pub(super) fn render_terminal_choice(
        &self,
        f: &mut Frame<'_>,
        rect: Rect,
        row: usize,
        mut spans: Vec<Span<'static>>,
    ) {
        let choices = self.terminal_choices();
        let choice = &choices[self.setting_index(Field::Terminal)];
        spans.push(Span::styled(
            format!(" {} ▾ ", choice.label),
            Style::default().bg(BLUE).fg(if choice.available {
                Color::White
            } else {
                Color::Yellow
            }),
        ));
        if self.terminals.pending || self.terminals.scan.is_some() {
            spans.push(Span::styled(
                format!("  {}", t("Scanning…")),
                Style::default().fg(MUTED),
            ));
        }
        self.hit(rect, Target::Setting(row, None));
        f.render_widget(Paragraph::new(Line::from(spans)), rect);
    }

    pub(super) fn render_terminal_picker(&self, f: &mut Frame<'_>, area: Rect) {
        let Some(selected) = &self.terminals.picker else {
            return;
        };
        let choices = self.terminal_choices();
        let current = choices
            .iter()
            .position(|choice| &choice.id == selected)
            .unwrap_or(0);
        let hint_text = t("Enter select · Esc close · r scan again");
        let content_width = choices
            .iter()
            .map(|choice| crate::kit::text::width(&choice.label) + 2)
            .max()
            .unwrap_or(20)
            .max(crate::kit::text::width(hint_text) + 2)
            .min(60) as u16;
        let content_height = (choices.len() as u16).max(1);
        let rect = crate::kit::layout::popup(
            area,
            content_width,
            content_height,
            crate::kit::layout::Anchor::Center,
        );
        if rect.width < 4 || rect.height < 3 {
            return;
        }
        crate::kit::layout::clear_popup(f, rect);
        self.hits.borrow_mut().clear();
        let hints = crate::kit::theme::key_hints_fit(
            &format!(" {hint_text} "),
            rect.width.saturating_sub(2) as usize,
            t("F1 more"),
        );
        let block = crate::kit::Panel::new(format!(" {} ", t("Terminal")))
            .focused(true)
            .hints(Line::from(hints))
            .block();
        let inner = block.inner(rect);
        f.render_widget(block, rect);
        let visible = inner.height as usize;
        if visible == 0 {
            return;
        }
        let offset = current.saturating_sub(visible.saturating_sub(1));
        let row = ALL_FIELDS
            .iter()
            .position(|field| *field == Field::Terminal)
            .unwrap();
        for (index, choice) in choices.iter().enumerate().skip(offset).take(visible) {
            let item = Rect::new(inner.x, inner.y + (index - offset) as u16, inner.width, 1);
            let style = if index == current {
                crate::theme::selected()
            } else if choice.available {
                Style::default()
            } else {
                Style::default().fg(crate::kit::theme::FAINT)
            };
            f.render_widget(
                Paragraph::new(format!(" {}", choice.label)).style(style),
                item,
            );
            self.hit(item, Target::Setting(row, Some(index)));
        }
    }
}
