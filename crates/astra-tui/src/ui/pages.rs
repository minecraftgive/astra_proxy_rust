//! Rules, Logs and Profiles pages.
use super::dashboard::{Target, MUTED};
use super::*;
use crate::kit::{
    theme::{self, Tone},
    widgets,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::Modifier,
};

impl Ui {
    pub(super) fn render_nodes(&self, f: &mut Frame<'_>, area: Rect) {
        let Some(core) = self.active_core() else {
            let block = self.focused_card("Nodes", focus::Region::Main);
            let inner = block.inner(area);
            f.render_widget(block, area);
            widgets::empty_state(f, inner, t("No profile yet · 8 then n to create one"), None);
            return;
        };
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(3)]).split(area);
        let source_area = rows[0];
        let mut x = source_area.x;
        let label = format!(" {} ", t("Source"));
        let label_w = (crate::kit::text::width(&label) as u16).min(source_area.width);
        f.render_widget(
            Paragraph::new(Span::styled(label, theme::label())),
            Rect::new(x, source_area.y, label_w, 1),
        );
        x = x.saturating_add(label_w);
        for source in &self.node_sources {
            let active = self.active_node_source.as_ref() == Some(&source.path);
            let (dirty, count) = self.node_source_status(source);
            let base = if source.kind == crate::client::protocol::NodeSourceKind::Companion {
                t("Companion").to_owned()
            } else {
                source.relative_or_name.clone()
            };
            let dot = if dirty { "● " } else { "" };
            let sub_icon = if source.subscription_url.is_some() {
                "↻ "
            } else {
                ""
            };
            let sub_badge = if source.subscription_url.is_some() {
                format!(" [{}]", t("Sub"))
            } else {
                String::new()
            };
            let miss = if !source.exists {
                format!(" · {}", t("new"))
            } else {
                String::new()
            };
            let ro = if !source.writable {
                format!(" · {}", t("ro"))
            } else {
                String::new()
            };
            let chip_text = format!(" {dot}{sub_icon}{base} ({count}){sub_badge}{miss}{ro} ");
            let width = crate::kit::text::width(&chip_text) as u16;
            let avail = source_area.right().saturating_sub(x);
            if avail < 4 {
                break;
            }
            let draw_w = width.min(avail);
            let rect = Rect::new(x, source_area.y, draw_w, 1);
            f.render_widget(
                Paragraph::new(Span::styled(chip_text, theme::chip(active, dirty))),
                rect,
            );
            self.hit(rect, Target::NodeSource(source.path.clone()));
            x = x.saturating_add(draw_w + 1);
        }
        let avail = source_area.right().saturating_sub(x);
        if avail > 6 {
            let hints = Line::from(crate::theme::key_hints_fit(
                t("[ ] source · A attach · S sub · X detach"),
                avail as usize,
                "",
            ));
            f.render_widget(
                Paragraph::new(hints),
                Rect::new(x, source_area.y, avail, 1),
            );
        }
        let editor_ref = self.node_editor.as_ref().filter(|e| {
            e.name == core.instance.name
                && (self.active_node_source.is_none() || e.source_path == self.active_node_source)
        });
        let dirty = editor_ref.is_some_and(Editor::is_dirty);
        let banner = if editor_ref.is_none() {
            self.editor_error
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|err| (err.to_owned(), Tone::Danger))
        } else if editor_ref.is_some_and(|e| e.read_only) {
            Some((
                t("External node file is read-only").to_owned(),
                Tone::Warning,
            ))
        } else if core.changed && !dirty {
            Some((
                t("Changed on disk but not applied · r reload").to_owned(),
                Tone::Warning,
            ))
        } else {
            None
        };
        let body = if let Some((warning, tone)) = banner {
            let parts = Layout::vertical([Constraint::Length(1), Constraint::Min(3)]).split(rows[1]);
            f.render_widget(
                Paragraph::new(format!(" {} {warning}", tone.icon()))
                    .style(Style::default().fg(tone.color())),
                parts[0],
            );
            parts[1]
        } else {
            rows[1]
        };
        if let Some(editor) = editor_ref {
            crate::editor::render(editor, f, body);
        } else {
            let block = self.focused_card("Nodes", focus::Region::Main);
            let inner = block.inner(body);
            f.render_widget(block, body);
            widgets::empty_state(f, inner, t("Loading nodes…"), None);
        }
    }

    pub(super) fn render_rules(&self, f: &mut Frame<'_>, area: Rect) {
        let Some(core) = self.active_core() else {
            let block = self.focused_card("Rules", focus::Region::Main);
            let inner = block.inner(area);
            f.render_widget(block, area);
            widgets::empty_state(f, inner, t("No profile yet · 8 then n to create one"), None);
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
                .map(|err| (err.to_owned(), Tone::Danger))
        } else if core.changed && !dirty {
            Some((
                t("Changed on disk but not applied · r reload").to_owned(),
                Tone::Warning,
            ))
        } else {
            None
        };
        let body = if let Some((warning, tone)) = banner {
            let parts = Layout::vertical([Constraint::Length(1), Constraint::Min(3)]).split(area);
            f.render_widget(
                Paragraph::new(format!(" {} {warning}", tone.icon()))
                    .style(Style::default().fg(tone.color())),
                parts[0],
            );
            parts[1]
        } else {
            area
        };
        if let Some(editor) = editor_ref {
            crate::editor::render(editor, f, body);
        } else {
            let block = self.focused_card("Rules", focus::Region::Main);
            let inner = block.inner(body);
            f.render_widget(block, body);
            widgets::empty_state(f, inner, t("Loading routing rules…"), None);
        }
    }

    pub(super) fn render_logs_page(&self, f: &mut Frame<'_>, area: Rect) {
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);
        let core = self.active_core().map(|r| r.instance.name.clone());
        let current = self.viewer.as_ref().map(|v| v.name.clone());
        let mut spans = vec![Span::styled(format!(" {} ", t("Source")), theme::label())];
        if let Some(name) = &core {
            let on = current.as_ref() == Some(name);
            spans.push(Span::styled(
                format!(" [ {} · {name} ", t("Core")),
                theme::chip(on, false),
            ));
            spans.push(Span::raw(" "));
        }
        if let Some(name) = current.as_ref().filter(|n| Some(*n) != core.as_ref()) {
            spans.push(Span::styled(format!(" {name} "), theme::chip(true, false)));
        }
        spans.push(Span::raw(" "));
        spans.extend(crate::theme::key_hints(&format!("F7 {}", t("TUI log"))));
        f.render_widget(Paragraph::new(Line::from(spans)), rows[0]);
        if let Some(viewer) = &self.viewer {
            crate::logs::render(viewer, f, rows[1]);
        } else {
            let block = self.focused_card("Logs", focus::Region::Main);
            let inner = block.inner(rows[1]);
            f.render_widget(block, rows[1]);
            widgets::empty_state(
                f,
                inner,
                if core.is_some() {
                    t("Log closed · Enter or [ opens the core log")
                } else {
                    t("No profile yet · 8 then n to create one")
                },
                None,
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
                let kind_tag = match row.instance.kind {
                    Kind::Core => "[C] ",
                    Kind::Server => "[S] ",
                };
                let mut first_spans = vec![
                    Span::styled(
                        if row.pid.is_some() { "● " } else { "○ " },
                        Style::default().fg(color),
                    ),
                    Span::styled(kind_tag, theme::label()),
                    Span::styled(
                        format!("{}  ", row.instance.name),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                ];
                if row.instance.kind == Kind::Core && active.as_deref() == Some(&row.instance.name)
                {
                    first_spans.push(widgets::badge(t("active"), Tone::Accent));
                    first_spans.push(Span::raw("  "));
                }
                first_spans.push(Span::styled(
                    t(&row.state).to_owned(),
                    Style::default().fg(color),
                ));
                if area.width >= 48 && !modes.is_empty() {
                    first_spans.push(Span::raw(format!("  {modes}")));
                }
                if row.changed {
                    first_spans.push(Span::styled(
                        t(" · reload pending"),
                        Style::default().fg(Tone::Warning.color()),
                    ));
                }
                let first = Line::from(first_spans);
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
        let title = format!("{} · {}", t("Profiles"), count);
        let block = self.focused_card(&title, focus::Region::Main);
        let content = block.inner(area);
        let list = List::new(items)
            .block(block)
            .highlight_style(crate::theme::selected())
            .highlight_symbol("› ");
        let rows = crate::kit::SelectableList::render(f, list, area, content, &mut state, count, 2);
        self.profile_viewport.set(rows.visible_capacity);
        self.hits.borrow_mut().bind_rows(&rows, Target::Row);
        if empty {
            widgets::empty_state(
                f,
                content,
                t("No profile yet."),
                Some(t("n new profile · : all commands")),
            );
        }
    }
}
