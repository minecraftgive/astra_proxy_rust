//! Rules, Logs and Profiles pages.
use super::dashboard::{card, Target, BLUE, MUTED};
use super::shell::duration;
use super::*;
use ratatui::{layout::Rect, style::Modifier};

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
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let details = self.details.get(&core.instance.name);
        let standalone = details.is_some_and(|d| d.modes.iter().any(|m| m == "Standalone"));
        let running = core.pid.is_some();
        let mut lines = vec![Line::from(vec![
            Span::styled(
                if running { " ● " } else { " ○ " },
                Style::default().fg(if running { Color::Green } else { MUTED }),
            ),
            Span::styled(core.instance.name.clone(), bold),
            Span::styled(
                format!(
                    "  ·  {}{}",
                    t(&core.state),
                    if running {
                        format!(" {}", duration(core.uptime))
                    } else {
                        String::new()
                    }
                ),
                Style::default().fg(MUTED),
            ),
        ])];
        if let Some(d) = details {
            let summary = if standalone {
                t("Standalone").to_owned()
            } else {
                tr!("{} rules", d.rules)
            };
            lines.push(Line::raw(format!(
                "   {summary}  ·  {} {}",
                t("Log level"),
                d.log_level.as_str().to_uppercase()
            )));
        }
        if core.changed {
            lines.push(Line::styled(
                t("   Changed on disk but not applied · reload it in Profiles"),
                Style::default().fg(Color::Yellow),
            ));
        }
        lines.push(Line::raw(""));
        if standalone {
            lines.push(Line::raw(tr!(
                "{} runs in standalone mode: every connection uses one outbound without routing rules.",
                core.instance.name
            )));
        } else {
            lines.push(Line::from(vec![
                Span::styled(" t ", Style::default().fg(Color::White).bg(BLUE)),
                Span::raw(format!(
                    " {}",
                    t("Test a route: host[:port] [tcp|udp] [process]")
                )),
            ]));
            lines.push(Line::styled(
                t("   Shows the matching rule, the expanded entry and the final action. Uses the applied rules; sends no traffic."),
                Style::default().fg(MUTED),
            ));
            if !running {
                lines.push(Line::styled(
                    t("   Route tests need the core running · c connects the profile"),
                    Style::default().fg(Color::Yellow),
                ));
            }
        }
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled(" / ", Style::default().fg(Color::White).bg(BLUE)),
            Span::raw(format!(
                " {}",
                t("Search rules: opens the rule editor with search; Enter jumps to the next match")
            )),
        ]));
        lines.push(Line::from(vec![
            Span::styled(" e ", Style::default().fg(Color::White).bg(BLUE)),
            Span::raw(format!(
                " {}",
                t("Edit rules (Ctrl-T inside the editor tests a route)")
            )),
        ]));
        lines.push(Line::from(vec![
            Span::styled(" 6 ", Style::default().fg(Color::White).bg(BLUE)),
            Span::raw(format!(
                " {}",
                t("Logs · set capture level ROUTE for each decision")
            )),
        ]));
        f.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(card("Rules · first match wins")),
            area,
        );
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
            viewer.render(f, rows[1]);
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
                let first = Line::from(vec![
                    Span::styled(
                        if row.pid.is_some() { "● " } else { "○ " },
                        Style::default().fg(color),
                    ),
                    Span::styled(
                        format!("{}  ", row.instance.name),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        if active.as_deref() == Some(&row.instance.name) {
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
        let empty = items.is_empty();
        let mut state = ListState::default();
        if !empty {
            state.select(Some(self.selections[self.index()]));
        }
        let block = self
            .focused_card("", focus::Region::Main)
            .title(self.profiles_title());
        let content = block.inner(area);
        let count = items.len();
        let list = List::new(items)
            .block(block)
            .highlight_style(crate::theme::selected())
            .highlight_symbol("› ");
        let rows =
            astra_tui_kit::SelectableList::render(f, list, area, content, &mut state, count, 2);
        self.profile_viewport.set(rows.visible_capacity);
        self.hits.borrow_mut().bind_rows(&rows, Target::Row);
        if area.width >= 40 {
            self.hit(
                Rect::new(area.x + 1, area.y, area.width.saturating_sub(2), 1),
                Target::Core,
            );
        }
        if empty {
            f.render_widget(
                Paragraph::new(t("n to add an instance")),
                area.inner(ratatui::layout::Margin::new(2, 1)),
            );
        }
    }
}
