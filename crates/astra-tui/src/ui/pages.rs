//! Rules, Logs and Profiles pages.
use super::dashboard::{card, Target, BLUE, MUTED};
use super::*;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::Modifier,
};

impl Ui {
    pub(super) fn render_rules(&self, f: &mut Frame<'_>, area: Rect) {
        let Some(core) = self.active_core() else {
            f.render_widget(
                Paragraph::new(t("No profile yet · 7 then n to create one"))
                    .style(Style::default().fg(MUTED))
                    .block(card("Rules")),
                area,
            );
            return;
        };
        let editor_ref = self
            .rule_editor
            .as_ref()
            .filter(|e| e.name == core.instance.name);
        let dirty = editor_ref.is_some_and(Editor::is_dirty);
        let banner = if editor_ref.is_none() {
            self.editor_error
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|err| (err.to_owned(), Color::Red))
        } else if core.changed && !dirty {
            Some((
                t("Changed on disk but not applied · r reload").to_owned(),
                Color::Yellow,
            ))
        } else {
            None
        };
        let body = if let Some((warning, color)) = banner {
            let parts = Layout::vertical([Constraint::Length(1), Constraint::Min(3)]).split(area);
            f.render_widget(
                Paragraph::new(format!(" {warning}")).style(Style::default().fg(color)),
                parts[0],
            );
            parts[1]
        } else {
            area
        };
        if let Some(editor) = editor_ref {
            crate::editor::render(editor, f, body);
        } else {
            f.render_widget(
                Paragraph::new(t("Loading routing rules…"))
                    .style(Style::default().fg(MUTED))
                    .block(card("Rules")),
                body,
            );
        }
    }

    pub(super) fn render_logs_page(&self, f: &mut Frame<'_>, area: Rect) {
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);
        let core = self.active_core().map(|r| r.instance.name.clone());
        let current = self.viewer.as_ref().map(|v| v.name.clone());
        let mut spans = vec![Span::styled(
            format!(" {} ", t("Source")),
            Style::default().fg(MUTED),
        )];
        if let Some(name) = &core {
            let on = current.as_ref() == Some(name);
            spans.push(Span::styled(
                format!(" [ {} · {name} ", t("Core")),
                if on {
                    Style::default().bg(BLUE).fg(Color::White)
                } else {
                    Style::default().fg(MUTED)
                },
            ));
            spans.push(Span::raw(" "));
        }
        if let Some(name) = current.as_ref().filter(|n| Some(*n) != core.as_ref()) {
            spans.push(Span::styled(
                format!(" {name} "),
                Style::default().bg(BLUE).fg(Color::White),
            ));
        }
        spans.push(Span::styled(
            format!("  F7 {}", t("TUI log")),
            Style::default().fg(MUTED),
        ));
        f.render_widget(Paragraph::new(Line::from(spans)), rows[0]);
        if let Some(viewer) = &self.viewer {
            crate::logs::render(viewer, f, rows[1]);
        } else {
            f.render_widget(
                Paragraph::new(if core.is_some() {
                    t("Log closed · Enter or [ opens the core log")
                } else {
                    t("No profile yet · 7 then n to create one")
                })
                .style(Style::default().fg(MUTED))
                .block(card("Logs")),
                rows[1],
            );
        }
    }

    pub(super) fn render_profiles(&self, f: &mut Frame<'_>, area: Rect) {
        let active = self.active_core().map(|r| r.instance.name.clone());
        let items: Vec<ListItem> = self
            .rows()
            .iter()
            .map(|row| {
                let color = crate::theme::state_color(&row.state);
                let details = self.details.get(&row.instance.name);
                let modes = details
                    .map(|details| {
                        details
                            .modes
                            .iter()
                            .map(|mode| t(mode))
                            .collect::<Vec<_>>()
                            .join(" + ")
                    })
                    .unwrap_or_default();
                let badge = match row.instance.kind {
                    Kind::Core => "[C] ",
                    Kind::Server => "[S] ",
                };
                let first = Line::from(vec![
                    Span::styled(
                        if row.pid.is_some() { "● " } else { "○ " },
                        Style::default().fg(color),
                    ),
                    Span::styled(badge, Style::default().fg(MUTED)),
                    Span::styled(
                        format!("{}  ", row.instance.name),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        if row.instance.kind == Kind::Core
                            && active.as_deref() == Some(&row.instance.name)
                        {
                            format!("{}  ", t("active"))
                        } else {
                            String::new()
                        },
                        Style::default().fg(BLUE),
                    ),
                    Span::styled(t(&row.state).to_owned(), Style::default().fg(color)),
                    Span::raw(if area.width >= 48 {
                        format!("  {modes}")
                    } else {
                        String::new()
                    }),
                    Span::styled(
                        if row.changed {
                            t(" · reload pending")
                        } else {
                            ""
                        },
                        Style::default().fg(Color::Yellow),
                    ),
                ]);
                let summary = if let Some(details) = details {
                    let mut summary = if details.config_unavailable {
                        t("Configuration unavailable").to_owned()
                    } else {
                        details.listeners.join(" · ")
                    };
                    if summary.is_empty() {
                        summary = t("No listeners").into();
                    }
                    summary
                } else {
                    row.instance
                        .config
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                };
                ListItem::new(Text::from(vec![
                    first,
                    Line::styled(format!("  {summary}"), Style::default().fg(MUTED)),
                ]))
            })
            .collect();
        let count = items.len();
        let empty = count == 0;
        let mut state = ListState::default();
        if !empty {
            state.select(Some(self.selected_profile.min(count - 1)));
        }
        let block = self
            .focused_card("", focus::Region::Main)
            .title(format!(" {} {} ", t("Profiles"), count));
        let content = block.inner(area);
        let list = List::new(items)
            .block(block)
            .highlight_style(crate::theme::selected())
            .highlight_symbol("› ");
        let rows = crate::kit::SelectableList::render(f, list, area, content, &mut state, count, 2);
        self.profile_viewport.set(rows.visible_capacity);
        self.hits.borrow_mut().bind_rows(&rows, Target::Row);
        if empty {
            f.render_widget(
                Paragraph::new(t("n to add an instance")),
                area.inner(ratatui::layout::Margin::new(2, 1)),
            );
        }
    }
}
