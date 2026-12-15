//! Page 6: `Profiles` — Kind-grouped master list (Core / Server-ready) + Summary / Editor / History detail (DESIGN.md §1.3 & §7.3).
use super::super::shell::*;
use super::super::*;
use super::{draw_vdivider, split_lr};
use crate::client::profiles::ProfilesSubview;
use crate::kit::badge::{format_duration, kv_line, status_dot};
use crate::kit::card::{Card, SegmentTab};
use crate::kit::layout::Width;
use crate::kit::text;
use crate::kit::theme::key_hints_fit;
use crate::kit::tokens::{self, Role};
use ratatui::{
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

impl Ui {
    fn filtered_profile_indices(&self) -> Vec<usize> {
        let query = self.profiles.filter.trim().to_ascii_lowercase();
        self.rows()
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                query.is_empty()
                    || row.instance.name.to_ascii_lowercase().contains(&query)
                    || row
                        .instance
                        .config
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .contains(&query)
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub(super) fn key_page_profiles(&mut self, key: event::KeyEvent) -> Input {
        if self.profiles.filtering {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => self.profiles.filtering = false,
                KeyCode::Backspace => {
                    self.profiles.filter.pop();
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.profiles.filter.clear();
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.profiles.filter.push(c);
                }
                _ => {}
            }
            return Input::Idle;
        }
        let visible = self.filtered_profile_indices();
        let count = self.rows().len();
        if count > 0 {
            self.selected_profile = self.selected_profile.min(count - 1);
        } else {
            self.selected_profile = 0;
        }
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        let no_ctrl_alt = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);

        match key.code {
            KeyCode::Up | KeyCode::Char('k') if no_ctrl_alt => {
                if let Some(pos) = visible.iter().position(|&i| i == self.selected_profile) {
                    if pos > 0 {
                        return self.client.select_profile_index(visible[pos - 1]);
                    }
                } else if let Some(&first) = visible.first() {
                    return self.client.select_profile_index(first);
                }
                Input::Idle
            }
            KeyCode::Down | KeyCode::Char('j') if no_ctrl_alt => {
                if let Some(pos) = visible.iter().position(|&i| i == self.selected_profile) {
                    if pos + 1 < visible.len() {
                        return self.client.select_profile_index(visible[pos + 1]);
                    }
                } else if let Some(&first) = visible.first() {
                    return self.client.select_profile_index(first);
                }
                Input::Idle
            }
            KeyCode::Home => {
                if let Some(&first) = visible.first() {
                    return self.client.select_profile_index(first);
                }
                Input::Idle
            }
            KeyCode::End | KeyCode::Char('G') if no_ctrl_alt => {
                if let Some(&last) = visible.last() {
                    return self.client.select_profile_index(last);
                }
                Input::Idle
            }
            KeyCode::PageDown => {
                let next = (self.selected_profile + self.profile_viewport.get().max(1))
                    .min(count.saturating_sub(1));
                self.client.select_profile_index(next)
            }
            KeyCode::Char('d') if ctrl => {
                let next = (self.selected_profile + self.profile_viewport.get().max(1))
                    .min(count.saturating_sub(1));
                self.client.select_profile_index(next)
            }
            KeyCode::PageUp => {
                let next = self
                    .selected_profile
                    .saturating_sub(self.profile_viewport.get().max(1));
                self.client.select_profile_index(next)
            }
            KeyCode::Char('u') if ctrl => {
                let next = self
                    .selected_profile
                    .saturating_sub(self.profile_viewport.get().max(1));
                self.client.select_profile_index(next)
            }
            KeyCode::Enter if no_ctrl_alt => {
                if self.profiles.subview == ProfilesSubview::Editor {
                    return self.operation(Operation::Edit);
                }
                self.client.activate_selected_profile(false)
            }
            KeyCode::Char('s') if no_ctrl_alt => {
                if let Some(row) = self.selected().cloned() {
                    if row.pid.is_some() {
                        let conns = if self.active_core().is_some_and(|a| a.instance.name == row.instance.name) {
                            self.live().map_or(0, |s| s.connections.len())
                        } else {
                            0
                        };
                        if conns > 0 {
                            self.prompt(Prompt::StopActive {
                                name: row.instance.name,
                                active_connections: conns,
                            });
                            return Input::Idle;
                        }
                        return Input::Run(Action::Disconnect(row.instance.name), None);
                    }
                    return self.operation(Operation::Start);
                }
                Input::Idle
            }
            KeyCode::Char('l') if no_ctrl_alt => self.operation(Operation::Reload),
            KeyCode::Char('n') if no_ctrl_alt => {
                self.wizard.open_for(None);
                Input::Idle
            }
            KeyCode::Char('i') if no_ctrl_alt => {
                self.prompt(Prompt::Import);
                Input::Idle
            }
            KeyCode::Char('D') if no_ctrl_alt => self.operation(Operation::Copy),
            KeyCode::Char('e') if no_ctrl_alt => {
                self.profiles.subview = ProfilesSubview::Editor;
                self.operation(Operation::Edit)
            }
            KeyCode::Char('E') if no_ctrl_alt => Input::ExternalEditor,
            KeyCode::Char('A') if no_ctrl_alt => self.client.toggle_selected_autostart(),
            KeyCode::Char('F') if no_ctrl_alt => self.operation(Operation::ForceStart),
            KeyCode::Char('v') if no_ctrl_alt => self
                .selected()
                .map(|r| Input::Run(Action::Validate(r.instance.name.clone()), None))
                .unwrap_or(Input::Idle),
            KeyCode::Delete if no_ctrl_alt => self.operation(Operation::Remove),
            _ => Input::Idle,
        }
    }

    pub(super) fn render_page_profiles(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let bp = Width::of(area.width);
        let single = bp == Width::Narrow;
        let (left_area, right_area, div_x) = if single {
            (area, None, None)
        } else {
            let (l, r, d) = split_lr(area, 42, 30);
            (l, Some(r), d)
        };

        let left_focused = self.is_pane_focused(true) || single;
        let left_card = Card::new(t("Profiles"))
            .focused(left_focused)
            .right(vec![
                Span::styled("n", pal.fg(Role::Accent).add_modifier(Modifier::BOLD)),
                Span::styled(format!(" {} ", t("new")), pal.fg(Role::TextMuted)),
            ])
            .render(f, left_area);
        let lr = left_card.inner;
        self.profile_viewport.set(lr.height.max(1) as usize);

        let visible = self.filtered_profile_indices();
        if visible.is_empty() {
            crate::kit::state::render_empty(
                f,
                lr,
                g.stopped,
                t("No profiles yet"),
                Some("~/.astra/config/configs/*.toml"),
                Some(&format!("n {} · i {}", t("New profile"), t("Import"))),
                Role::TextMuted,
            );
        } else {
            // Kind grouping per DESIGN.md §7.3: Core group shown; Server group hidden when empty.
            let active_name = self.active_core().map(|r| r.instance.name.as_str());
            let mut y = lr.y;
            if y < lr.bottom() {
                let hdr = format!("{} · {}", t("CORE").to_uppercase(), visible.len());
                f.render_widget(
                    Paragraph::new(Span::styled(
                        hdr,
                        pal.fg(Role::TextFaint).add_modifier(Modifier::BOLD),
                    )),
                    Rect::new(lr.x + 1, y, lr.width.saturating_sub(2), 1),
                );
                y += 1;
            }

            let sel_foc = pal
                .style(Role::OnAccent, Role::AccentBg)
                .add_modifier(Modifier::BOLD);
            let sel_in = pal.bg(Role::SelSubtle);

            for &idx in &visible {
                if y >= lr.bottom() {
                    break;
                }
                let row = &self.rows()[idx];
                let is_sel = idx == self.selected_profile;
                let is_active = active_name == Some(row.instance.name.as_str());
                let row_rect = Rect::new(lr.x, y, lr.width, 1);
                let base_st = if is_sel {
                    if left_focused {
                        sel_foc
                    } else {
                        sel_in
                    }
                } else {
                    Style::default()
                };
                if is_sel {
                    f.render_widget(
                        Paragraph::new(" ".repeat(lr.width as usize)).style(base_st),
                        row_rect,
                    );
                }
                let (dot, dot_role) = status_dot(&row.state);
                let auto = self
                    .details
                    .get(&row.instance.name)
                    .is_some_and(|d| d.auto_start);
                let mut tag = String::new();
                if row.changed {
                    tag.push_str(g.changed);
                    tag.push(' ');
                }
                if auto {
                    tag.push_str("auto ");
                }
                if row.pid.is_some() {
                    tag.push_str(&format_duration(row.uptime));
                } else {
                    tag.push_str(state_label(&row.state));
                }
                let tag_w = text::width(&tag) as u16;
                let name_budget = lr.width.saturating_sub(tag_w + 8) as usize;
                let marker_st = if is_sel && left_focused {
                    sel_foc
                } else {
                    base_st.patch(pal.fg(Role::Accent))
                };
                let dot_st = if is_sel && left_focused {
                    sel_foc
                } else {
                    base_st.patch(pal.fg(dot_role))
                };
                let tag_st = if is_sel && left_focused {
                    sel_foc
                } else if row.changed {
                    base_st.patch(pal.fg(Role::Warning))
                } else {
                    base_st.patch(pal.fg(Role::TextMuted))
                };

                f.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(" ", base_st),
                        Span::styled(
                            if is_active { g.active_mark } else { " " },
                            marker_st,
                        ),
                        Span::styled(" ", base_st),
                        Span::styled(dot, dot_st),
                        Span::styled(" ", base_st),
                        Span::styled(
                            text::truncate_cells(&row.instance.name, name_budget, g.ellipsis),
                            base_st.add_modifier(Modifier::BOLD),
                        ),
                    ])),
                    Rect::new(lr.x, y, lr.width.saturating_sub(tag_w + 1), 1),
                );
                if tag_w + 1 < lr.width {
                    f.render_widget(
                        Paragraph::new(Span::styled(tag, tag_st)),
                        Rect::new(lr.right().saturating_sub(tag_w + 1), y, tag_w, 1),
                    );
                }
                self.hit(row_rect, Target::ProfileRow(idx));
                y += 1;
            }
        }

        if let Some(ra) = right_area {
            let segs = [
                SegmentTab::new(t("Summary")),
                SegmentTab::new(t("Editor")),
                SegmentTab::new(t("History")),
            ];
            let active_seg = self.profiles.subview.index();
            let right_card = Card::new("")
                .focused(self.is_pane_focused(false))
                .segments(&segs, active_seg)
                .render(f, ra);
            for (rect, idx) in right_card.segment_hits {
                self.hit(rect, Target::Segment(idx));
            }
            self.render_profile_detail(f, right_card.inner);
            draw_vdivider(f, area, div_x);
        }
    }

    fn render_profile_detail(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let g = pal.glyphs();
        if area.width < 12 || area.height < 2 {
            return;
        }
        let Some(row) = self.selected() else {
            crate::kit::state::render_empty(
                f,
                area,
                g.dash,
                t("Select a profile"),
                None,
                None,
                Role::TextFaint,
            );
            return;
        };
        let x = area.x + 1;
        let w = area.width.saturating_sub(2);
        let mut y = area.y;

        match self.profiles.subview {
            ProfilesSubview::Summary => {
                let (dot, dot_role) = status_dot(&row.state);
                let is_active = self
                    .active_core()
                    .is_some_and(|a| a.instance.name == row.instance.name);
                let mut hdr = vec![
                    Span::styled(
                        format!("{}  ", row.instance.name),
                        pal.fg(Role::Text).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{dot} {}", state_label(&row.state)),
                        pal.fg(dot_role),
                    ),
                ];
                if is_active {
                    hdr.push(Span::styled(
                        format!("   {} {}", g.active_mark, t("active")),
                        pal.fg(Role::Accent),
                    ));
                }
                f.render_widget(Paragraph::new(Line::from(hdr)), Rect::new(x, y, w, 1));
                y += 2;

                let details = self.details.get(&row.instance.name);
                let insp = self
                    .profiles
                    .inspection
                    .as_ref()
                    .filter(|i| i.instance == row.instance.name);
                let path_str = text::truncate_middle(
                    &row.instance.config.display().to_string(),
                    w.saturating_sub(13) as usize,
                );
                let listeners = insp
                    .filter(|i| !i.listeners.is_empty())
                    .map(|i| i.listeners.join(" · "))
                    .or_else(|| {
                        details
                            .filter(|d| !d.listeners.is_empty())
                            .map(|d| d.listeners.join(" · "))
                    })
                    .unwrap_or_else(|| g.dash.to_owned());
                let counts = details
                    .map(|d| format!("{} {} · {} {}", d.outbound_count, t("nodes"), d.rules, t("rules")))
                    .unwrap_or_else(|| g.dash.to_owned());
                let auto = details.is_some_and(|d| d.auto_start);

                let items = [
                    (t("Path"), path_str, Role::TextMuted),
                    (t("Listeners"), listeners, Role::Text),
                    (t("Summary"), counts, Role::Text),
                    (
                        t("Autostart"),
                        if auto { g.ok.to_owned() } else { g.dash.to_owned() },
                        if auto { Role::Success } else { Role::TextFaint },
                    ),
                    (
                        "PID",
                        row.pid
                            .map(|p| p.to_string())
                            .unwrap_or_else(|| g.dash.to_owned()),
                        Role::TextMuted,
                    ),
                ];
                for (lbl, val, role) in items {
                    if y >= area.bottom().saturating_sub(2) {
                        break;
                    }
                    f.render_widget(
                        Paragraph::new(kv_line(
                            lbl,
                            vec![Span::styled(
                                text::truncate_cells(&val, w.saturating_sub(13) as usize, g.ellipsis),
                                pal.fg(role),
                            )],
                            12,
                        )),
                        Rect::new(x, y, w, 1),
                    );
                    y += 1;
                }
                if row.changed && y + 1 < area.bottom() {
                    y += 1;
                    f.render_widget(
                        Paragraph::new(Line::from(vec![
                            Span::styled(
                                format!("{} {} · ", g.changed, t("Changed on disk")),
                                pal.fg(Role::Warning),
                            ),
                            Span::styled("l", pal.fg(Role::Accent).add_modifier(Modifier::BOLD)),
                            Span::styled(format!(" {}", t("Reload")), pal.fg(Role::TextMuted)),
                        ])),
                        Rect::new(x, y, w, 1),
                    );
                }
                let hint_text = if row.pid.is_some() {
                    t("s Stop · R Restart · l Reload · E External editor")
                } else {
                    t("s Start · Enter Activate · D Duplicate · Del Remove")
                };
                f.render_widget(
                    Paragraph::new(Line::from(key_hints_fit(hint_text, w as usize, t("? more")))),
                    Rect::new(x, area.bottom() - 1, w, 1),
                );
            }
            ProfilesSubview::Editor => {
                crate::kit::state::render_empty(
                    f,
                    area,
                    g.chevron_r,
                    t("Configuration editor"),
                    Some(&row.instance.config.display().to_string()),
                    Some(&format!(
                        "Enter {} · v {} · E {}",
                        t("edit"),
                        t("validate"),
                        t("external editor")
                    )),
                    Role::Accent,
                );
            }
            ProfilesSubview::History => {
                if self.audit_trail.is_empty() {
                    crate::kit::state::render_empty(
                        f,
                        area,
                        g.dash,
                        t("No recorded history yet"),
                        None,
                        None,
                        Role::TextFaint,
                    );
                } else {
                    for entry in self.audit_trail.iter().rev().take(area.height as usize) {
                        if y >= area.bottom() {
                            break;
                        }
                        let (icon, role) = if entry.ok {
                            (g.ok, Role::Success)
                        } else {
                            (g.fail, Role::Danger)
                        };
                        f.render_widget(
                            Paragraph::new(Line::from(vec![
                                Span::styled(format!("{icon} "), pal.fg(role)),
                                Span::styled(
                                    text::truncate_cells(
                                        &format!("{} · {}", entry.action, entry.status),
                                        w.saturating_sub(3) as usize,
                                        g.ellipsis,
                                    ),
                                    pal.fg(Role::Text),
                                ),
                            ])),
                            Rect::new(x, y, w, 1),
                        );
                        y += 1;
                    }
                }
            }
        }
    }
}
