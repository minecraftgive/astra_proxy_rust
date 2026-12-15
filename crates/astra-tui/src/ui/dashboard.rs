//! Overview page and shared mouse hit testing. Never synthesize telemetry.
use super::connections::{ConnectionRow, ConnectionRowKey};
use super::shell::{CONNECTIONS, PROXIES};
use super::*;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{layout::Rect, style::Modifier, widgets::Sparkline};

pub(super) use crate::theme::{BLUE, MUTED};

#[derive(Clone)]
pub(super) enum Target {
    TaskDetails,
    Page(usize),
    TopPage(crate::client::layout::PageId),
    NodeSource(std::path::PathBuf),
    Row(usize),
    Back,
    Runtime(astra_model::runtime::Command),
    Group(usize),
    Member(usize),
    /// A node row of a group unfolded in the Overview: (group, member).
    OverviewMember(usize, usize),
    Connection(u64),
    DnsQuery(String, u64),
    DnsQueryField(usize),
    DnsQueryRun,
    DnsStatus,
    ConnectionRow(ConnectionRowKey),
    Connect,
    Palette(usize),
    NetTools,
    /// A settings row and, when every choice is shown, the clicked choice.
    Setting(usize, Option<usize>),
}

fn fit_cells(text: &str, width: usize) -> String {
    crate::kit::text::truncate_cells(text, width, "…")
}

fn pad_cells(text: &str, width: usize) -> String {
    crate::kit::text::pad_cells(text, width)
}

/// Current instance state as a status glyph, semantic colour, and optional word.
fn indicator_state(row: &Row) -> (&'static str, Color, Option<&str>) {
    use crate::client::overview::InstanceState;
    match crate::client::overview::indicator_state(row) {
        InstanceState::Starting => ("●", Color::Yellow, Some(t("Starting"))),
        InstanceState::Error => ("●", Color::Red, Some(t(&row.state))),
        InstanceState::Running => ("●", Color::Green, None),
        InstanceState::Stopped => ("○", MUTED, None),
    }
}

fn notice_tone(color: Color) -> crate::theme::Tone {
    match color {
        Color::Red => crate::theme::Tone::Danger,
        Color::Yellow => crate::theme::Tone::Warning,
        Color::Green => crate::theme::Tone::Success,
        _ => crate::theme::Tone::Info,
    }
}

pub(super) fn badge_tone(kind: crate::client::live::BadgeKind) -> crate::theme::Tone {
    use crate::client::live::BadgeKind;
    match kind {
        BadgeKind::Paused | BadgeKind::Stale | BadgeKind::IngressPaused => {
            crate::theme::Tone::Warning
        }
        BadgeKind::Reconnecting => crate::theme::Tone::Danger,
        BadgeKind::Partial => crate::theme::Tone::Neutral,
    }
}

pub(super) fn card(title: &str) -> Block<'_> {
    crate::kit::Panel::new(format!(" {} ", t(title))).block()
}

impl Ui {
    pub(super) fn navigate(&mut self, page: usize) -> Input {
        if self.page != page && page == shell::SETTINGS {
            self.previous_page = self.page;
        }
        self.focus = Default::default();
        self.rule_sim_focus = false;
        let input = self.client.navigate(page);
        self.sync_overview_cursor(None);
        input
    }
    pub(super) fn navigate_top_page(&mut self, id: crate::client::layout::PageId) -> Input {
        let target_page = id.default_sub_page();
        if self.page != target_page && target_page == shell::SETTINGS {
            self.previous_page = self.page;
        }
        self.focus = Default::default();
        self.rule_sim_focus = false;
        let input = self.client.navigate_top_page(id);
        self.sync_overview_cursor(None);
        input
    }
    pub(super) fn navigate_number_key(&mut self, index: usize) -> Input {
        let visible = self.visible_main_pages();
        if let Some(&page_id) = visible.get(index) {
            self.navigate_top_page(page_id)
        } else {
            Input::Idle
        }
    }
    fn notices(&self) -> Vec<(Color, String)> {
        use crate::client::overview::Severity;
        self.client
            .notices()
            .into_iter()
            .map(|(severity, text)| {
                (
                    match severity {
                        Severity::Success => Color::Green,
                        Severity::Warning => Color::Yellow,
                        Severity::Error => Color::Red,
                    },
                    text,
                )
            })
            .collect()
    }

    pub(super) fn overview_input(&self) -> bool {
        self.live_input() && self.runtime_picker.is_none() && self.palette.is_none()
    }

    pub(super) fn hit(&self, rect: Rect, target: Target) {
        if rect.width > 0 && rect.height > 0 {
            self.hits.borrow_mut().insert(rect, target);
        }
    }

    pub(super) fn button(&self, f: &mut Frame<'_>, area: Rect, label: &str, target: Target) {
        self.button_enabled(f, area, label, target, true);
    }

    pub(super) fn is_region_focused(&self, region: focus::Region) -> bool {
        self.focus.region == region && self.palette.is_none() && self.prompt.is_none()
    }

    pub(super) fn connection_title_line(
        &self,
        text: String,
        truncated: bool,
        focused: bool,
    ) -> Line<'static> {
        let mut spans = vec![Span::raw(" ")];
        for (kind, label) in self.connection_badge_list() {
            spans.push(crate::kit::widgets::badge(&label, badge_tone(kind)));
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(text, crate::kit::theme::panel_title(focused)));
        if truncated {
            spans.push(Span::raw(" "));
            spans.push(crate::kit::widgets::badge(
                t("partial sample"),
                crate::theme::Tone::Neutral,
            ));
        }
        spans.push(Span::raw(" "));
        Line::from(spans)
    }

    /// A disabled button is dimmed and never registers a click target.
    pub(super) fn button_enabled(
        &self,
        f: &mut Frame<'_>,
        area: Rect,
        label: &str,
        target: Target,
        enabled: bool,
    ) {
        let style = crate::kit::theme::button(enabled, false);
        f.render_widget(Paragraph::new(format!(" {} ", t(label))).style(style), area);
        if enabled {
            self.hit(area, target);
        }
    }

    /// One rate row; `short` labels them P / D when the header runs out of room.
    pub(super) fn rate_spans(
        &self,
        index: usize,
        compact: bool,
        short: bool,
    ) -> Vec<Span<'static>> {
        let available = self.runtime_rates_available();
        let arrow = if index == 0 { "↑" } else { "↓" };
        let color = if index == 0 {
            crate::kit::theme::UPLOAD
        } else {
            crate::kit::theme::DOWNLOAD
        };
        let style = |value: u64, color: Color| {
            if !available || value == 0 {
                Style::default().fg(MUTED)
            } else {
                Style::default().fg(color)
            }
        };
        let value = |bytes| live::rate_value(available.then_some(bytes), compact);
        let proxy_label = if short {
            t("Proxy (short)")
        } else {
            t("Proxy")
        };
        let direct_label = if short {
            t("Direct (short)")
        } else {
            t("Direct")
        };
        vec![
            Span::styled(format!("{proxy_label} "), crate::kit::theme::label()),
            Span::styled(
                format!("{arrow} {}/s", value(self.runtime.rates[index])),
                style(self.runtime.rates[index], color),
            ),
            Span::styled(" · ", crate::kit::theme::separator()),
            Span::styled(format!("{direct_label} "), crate::kit::theme::label()),
            Span::styled(
                format!("{arrow} {}/s", value(self.runtime.direct_rates[index])),
                style(self.runtime.direct_rates[index], color),
            ),
            Span::raw(" "),
        ]
    }

    pub(super) fn render_right_aligned(
        f: &mut Frame<'_>,
        area: Rect,
        mut left: Vec<Span<'static>>,
        right: Vec<Span<'static>>,
    ) {
        let left_width: usize = left.iter().map(Span::width).sum();
        let right_width: usize = right.iter().map(Span::width).sum();
        if right_width < area.width as usize && left_width + right_width >= area.width as usize {
            let mut remaining = (area.width as usize).saturating_sub(right_width + 1);
            left = left
                .into_iter()
                .filter_map(|span| {
                    if remaining == 0 {
                        return None;
                    }
                    let text = fit_cells(&span.content, remaining);
                    remaining = remaining.saturating_sub(Line::from(text.as_str()).width());
                    Some(Span::styled(text, span.style))
                })
                .collect();
        }
        let left_width: usize = left.iter().map(Span::width).sum();
        if !right.is_empty() && left_width + right_width < area.width as usize {
            left.push(Span::raw(
                " ".repeat(area.width as usize - left_width - right_width),
            ));
            left.extend(right);
        }
        f.render_widget(Paragraph::new(Line::from(left)), area);
    }

    pub(super) fn render_overview(&self, f: &mut Frame<'_>, area: Rect) {
        self.record_live_viewport(live::Viewport::Overview, 0);
        self.record_live_viewport(live::Viewport::Groups, 0);
        let Some(row) = self.active_core() else {
            let inner = crate::kit::Panel::new(format!(" {} ", t("Overview"))).render(f, area);
            crate::kit::widgets::empty_state(
                f,
                inner,
                t(
                    "No profile yet. Press 7 for Profiles, then n to create a proxy instance; : lists every command.",
                ),
                None,
            );
            return;
        };
        let notices = self.notices();
        let notice_lines: usize = notices
            .iter()
            .map(|(_, text)| {
                (crate::kit::text::width(text) + 3)
                    .div_ceil(area.width.saturating_sub(2).max(1) as usize)
                    .max(1)
            })
            .sum();
        let bands = Layout::vertical([
            Constraint::Length(if notices.is_empty() {
                0
            } else {
                (notice_lines.saturating_add(2).min(u16::MAX as usize) as u16)
                    .min(area.height.saturating_sub(3))
            }),
            Constraint::Length(self.runtime_controls_height(area.width)),
            Constraint::Min(0),
        ])
        .split(area);
        if !notices.is_empty() {
            let max_tone = if notices.iter().any(|(c, _)| *c == Color::Red) {
                crate::theme::Tone::Danger
            } else if notices.iter().any(|(c, _)| *c == Color::Yellow) {
                crate::theme::Tone::Warning
            } else {
                crate::theme::Tone::Success
            };
            let lines: Vec<_> = notices
                .into_iter()
                .map(|(color, text)| {
                    let tone = notice_tone(color);
                    Line::from(vec![
                        Span::styled(
                            format!(" {} ", tone.icon()),
                            Style::default().fg(tone.color()),
                        ),
                        Span::raw(text),
                    ])
                })
                .collect();
            f.render_widget(
                Paragraph::new(lines).wrap(Wrap { trim: false }).block(
                    crate::kit::Panel::new(format!(" {} ", t("Attention")))
                        .tone(max_tone)
                        .block(),
                ),
                bands[0],
            );
        }
        self.render_runtime_modes(f, bands[1]);

        self.render_overview_cards(f, bands[2], row);
    }

    /// Connections are the main area; errors sit above, groups below or beside.
    fn render_overview_cards(&self, f: &mut Frame<'_>, area: Rect, row: &Row) {
        if area.height < 3 {
            return;
        }
        if self.live_state.traffic_expanded && area.width >= 80 && area.height >= 10 {
            let requested = ((area.height as u32 * 40 / 100) as u16).clamp(6, 14);
            let traffic_height = requested.min(area.height.saturating_sub(4));
            let rows = Layout::vertical([Constraint::Length(traffic_height), Constraint::Min(0)])
                .split(area);
            self.render_traffic(f, rows[0], row);
            self.render_overview_main(f, rows[1], row);
        } else {
            self.render_overview_main(f, area, row);
        }
    }

    fn render_overview_main(&self, f: &mut Frame<'_>, area: Rect, row: &Row) {
        let connection_count = self.connection_rows().len();
        let width_tier = crate::kit::layout::Width::of(area.width);
        if width_tier == crate::kit::layout::Width::Wide {
            let sidebar = ((u32::from(area.width) * 29 / 100) as u16).max(48);
            let columns =
                Layout::horizontal([Constraint::Min(0), Constraint::Length(sidebar)]).split(area);
            self.overview_item_count.set(connection_count);
            self.render_overview_connections(f, columns[0], false);
            if columns[1].height >= 12 {
                let right =
                    Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)])
                        .split(columns[1]);
                self.render_snapshot(f, right[0]);
                self.render_dns_preview(f, right[1]);
            } else {
                self.render_snapshot(f, columns[1]);
            }
            return;
        }
        let narrow = width_tier == crate::kit::layout::Width::Narrow;
        let groups_height = 6.min(area.height.saturating_sub(4));
        let groups_visible = groups_height >= 4;
        let (limit, groups_start) = match self.live() {
            Some(snapshot) if narrow && groups_visible => (
                connection_count + snapshot.groups.len(),
                self.overview_cursor.saturating_sub(connection_count),
            ),
            Some(_) => (connection_count, 0),
            None => (0, 0),
        };
        self.overview_item_count.set(limit);
        if groups_visible {
            let rows = Layout::vertical([Constraint::Min(0), Constraint::Length(groups_height)])
                .split(area);
            self.render_overview_connections(f, rows[0], narrow);
            let title = self
                .live()
                .map(|snapshot| tr!("Proxy groups · {}", snapshot.groups.len()))
                .unwrap_or_else(|| t("Proxy groups").to_owned());
            self.render_groups_panel(f, rows[1], &title, true, groups_start);
        } else {
            self.render_overview_connections(f, area, narrow);
        }
        let _ = row;
    }

    fn render_snapshot(&self, f: &mut Frame<'_>, area: Rect) {
        let block = self.focused_card("Snapshot", focus::Region::Secondary);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let muted = Style::default().fg(MUTED);
        f.render_widget(
            Paragraph::new(self.instance_indicator()),
            Rect::new(inner.x, inner.y, inner.width, 1),
        );
        let footer = inner.height >= 6;
        let bottom = if footer {
            inner.bottom() - 1
        } else {
            inner.bottom()
        };
        let mut y = inner.y + 1;
        if y < bottom {
            self.render_traffic_totals(f, Rect::new(inner.x, y, inner.width, 1));
            y += 1;
        }
        if bottom.saturating_sub(y) >= 4 {
            y += 1;
            let label = self
                .live()
                .map(|snapshot| tr!("Proxy groups · {}", snapshot.groups.len()))
                .unwrap_or_else(|| t("Proxy groups").to_owned());
            f.render_widget(
                Paragraph::new(Span::styled(label, muted)),
                Rect::new(inner.x, y, inner.width, 1),
            );
            y += 1;
        }
        let remaining = bottom.saturating_sub(y);
        let group_rows = if self.overview_unfolded.is_some() {
            self.overview_group_rows().len().min(8) as u16
        } else {
            2
        };
        let available = remaining.saturating_sub(group_rows);
        let supported = self
            .runtime
            .telemetry
            .as_ref()
            .is_some_and(|meta| meta.chains.is_some());
        let path_height = if supported && available >= 3 {
            available.min(11)
        } else if remaining >= 3 {
            1
        } else {
            0
        };
        self.render_group_rows(
            f,
            Rect::new(
                inner.x,
                y,
                inner.width,
                remaining.saturating_sub(path_height),
            ),
            0,
        );
        if path_height > 0 {
            self.render_chain(
                f,
                Rect::new(inner.x, bottom - path_height, inner.width, path_height),
            );
        }
        if footer {
            let text = if self.focus.region == focus::Region::Secondary {
                format!(
                    " {} · {}",
                    t("↑↓ move · →/← fold · Enter pick · t test"),
                    t("b period")
                )
            } else {
                format!(" {} · {}", t("Tab groups · 7 profiles"), t("b period"))
            };
            f.render_widget(
                Paragraph::new(Line::from(crate::kit::theme::key_hints_fit(
                    &text,
                    inner.width as usize,
                    t("F1 more"),
                ))),
                Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
            );
        }
    }

    fn render_traffic_totals(&self, f: &mut Frame<'_>, area: Rect) {
        let totals = self.session_traffic();
        let compact = crate::kit::layout::Width::of(area.width) < crate::kit::layout::Width::Medium;
        let value = |bytes, short| live::rate_value(bytes, short).trim().to_owned();
        let label_style = crate::kit::theme::label();
        let sep_style = crate::kit::theme::separator();
        let stale = !self.runtime.error.is_empty()
            || self
                .runtime
                .received
                .is_none_or(|at| at.elapsed() > Duration::from_secs(3))
            || self.runtime.telemetry.as_ref().is_some_and(|meta| {
                meta.coverage != astra_model::runtime::Coverage::Complete
                    || meta.sample_age_ms.saturating_add(
                        self.runtime
                            .received
                            .map_or(0, |at| at.elapsed().as_millis() as u64),
                    ) > 3000
            });
        let node = self.node_traffic();
        let build = |short_labels: bool, short_values: bool| {
            let proxy_label = if short_labels {
                t("Proxy (short)")
            } else {
                t("Proxy")
            };
            let direct_label = if short_labels {
                t("Direct (short)")
            } else {
                t("Direct")
            };
            let node_style = if stale {
                Style::default().fg(MUTED)
            } else {
                Style::default().add_modifier(Modifier::BOLD)
            };
            Line::from(vec![
                Span::styled(format!("{proxy_label} "), label_style),
                Span::styled(
                    value(totals.map(|(proxy, _)| proxy), short_values),
                    Style::default().fg(BLUE),
                ),
                Span::styled(" · ", sep_style),
                Span::styled(format!("{direct_label} "), label_style),
                Span::styled(
                    value(totals.map(|(_, direct)| direct), short_values),
                    Style::default().fg(Color::Green),
                ),
                Span::styled(" │ ", sep_style),
                Span::styled(
                    format!("{} ", self.live_state.traffic_period.label()),
                    label_style,
                ),
                Span::styled(value(node, short_values), node_style),
                Span::styled(if stale { " ~" } else { "" }, label_style),
            ])
        };
        let mut line = build(false, compact);
        if line.width() > area.width as usize {
            line = build(false, true);
        }
        if line.width() > area.width as usize {
            line = build(true, true);
        }
        f.render_widget(Paragraph::new(line), area);
    }

    fn render_groups_panel(
        &self,
        f: &mut Frame<'_>,
        area: Rect,
        title: &str,
        indicator: bool,
        start: usize,
    ) {
        let block = self.focused_card(title, focus::Region::Secondary);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let mut y = inner.y;
        if indicator {
            f.render_widget(
                Paragraph::new(self.instance_indicator()),
                Rect::new(inner.x, y, inner.width, 1),
            );
            y += 1;
        }
        self.render_group_rows(
            f,
            Rect::new(inner.x, y, inner.width, inner.bottom().saturating_sub(y)),
            start,
        );
    }

    fn instance_indicator(&self) -> Line<'static> {
        let mut spans = vec![Span::raw(" ")];
        if let Some(core) = self.active_core() {
            let (flag, color, word) = indicator_state(core);
            spans.push(Span::styled(flag.to_owned(), Style::default().fg(color)));
            if let Some(word) = word {
                spans.push(Span::styled(format!(" {word}"), Style::default().fg(color)));
            }
            spans.push(Span::raw(format!(" {}", core.instance.name)));
            if let Some(d) = self.details.get(&core.instance.name) {
                if !d.modes.is_empty() {
                    let modes: Vec<_> = d.modes.iter().map(|m| t(m)).collect();
                    spans.push(Span::styled(
                        format!(" · {}", modes.join(" + ")),
                        Style::default().fg(MUTED),
                    ));
                }
            }
        }
        Line::from(spans)
    }

    fn render_group_rows(&self, f: &mut Frame<'_>, area: Rect, start: usize) {
        self.record_live_viewport(
            live::Viewport::OverviewGroups,
            if area.width > 0 {
                area.height as usize
            } else {
                0
            },
        );
        if area.width == 0 || area.height == 0 {
            return;
        }
        let Some(snapshot) = self.live() else {
            let outbounds = self
                .active_core()
                .and_then(|r| self.details.get(&r.instance.name))
                .map(|d| d.outbounds.join("  ·  "))
                .unwrap_or_default();
            if outbounds.is_empty() {
                crate::kit::widgets::empty_state(
                    f,
                    area,
                    t("Groups appear after connecting."),
                    None,
                );
            } else {
                f.render_widget(
                    Paragraph::new(outbounds)
                        .wrap(Wrap { trim: false })
                        .style(Style::default().fg(MUTED)),
                    area.inner(ratatui::layout::Margin::new(1, 0)),
                );
            }
            return;
        };
        let name_width = snapshot
            .groups
            .iter()
            .map(|g| Line::from(g.name.as_str()).width())
            .max()
            .unwrap_or(0)
            .min(18);
        let visible = area.height as usize;
        // Groups and, under an unfolded group, its nodes as a fold-out menu.
        let rows = self.overview_group_rows();
        let total = rows.len();
        let focused = self.focus.region == focus::Region::Secondary;
        let cursor = self.overview_group_row();
        let selected = if focused {
            rows.iter().position(|row| *row == cursor)
        } else if self.overview_cursor >= self.connection_rows().len()
            && self.overview_cursor < self.overview_item_count.get()
        {
            rows.iter().position(|row| *row == (start, None))
        } else {
            None
        };
        let start = self.live_list_offset(live::Viewport::OverviewGroups, selected, total, visible);
        let highlight = |row: (usize, Option<usize>)| {
            if focused && row == cursor {
                crate::theme::selected_keep_colors()
            } else {
                Style::default()
            }
        };
        for (offset, &(group_index, member_index)) in
            rows.iter().skip(start).take(visible).enumerate()
        {
            let group = &snapshot.groups[group_index];
            let rect = Rect::new(area.x, area.y + offset as u16, area.width, 1);
            let open = self.overview_unfolded.as_deref() == Some(group.name.as_str());
            if let Some(member_index) = member_index {
                let member = &group.members[member_index];
                let pending = self.proxy_member_pending(&group.name, &member.name);
                let chosen = group.selected.as_deref() == Some(member.name.as_str()) || pending;
                let accent = Style::default().fg(BLUE).add_modifier(Modifier::BOLD);
                f.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled("   │ ", Style::default().fg(MUTED)),
                        Span::styled(if chosen { "✓ " } else { "  " }, accent),
                        Span::styled(
                            format!(
                                "{}  ",
                                if pending {
                                    format!("{} · {}", member.name, t("Selecting…"))
                                } else {
                                    member.name.clone()
                                }
                            ),
                            if chosen { accent } else { Style::default() },
                        ),
                        live::delay_span(member.delay_ms, member.alive),
                    ]))
                    .style(highlight((group_index, Some(member_index)))),
                    rect,
                );
                self.hit(rect, Target::OverviewMember(group_index, member_index));
                continue;
            }
            let selected = group.selected.as_deref().unwrap_or("—");
            let member = group.members.iter().find(|m| m.name == selected);
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(if open { "▾" } else { "▸" }, Style::default().fg(MUTED)),
                    Span::styled(
                        format!("{} ", crate::kit::text::fit_column(&group.name, name_width)),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        if group.mode == "select" { "  " } else { "⟳ " },
                        Style::default().fg(MUTED),
                    ),
                    Span::raw(format!("→ {selected}  ")),
                    if group.testing {
                        Span::styled(t("Testing…").to_owned(), Style::default().fg(MUTED))
                    } else {
                        live::delay_span(
                            member.and_then(|m| m.delay_ms),
                            member.and_then(|m| m.alive),
                        )
                    },
                ]))
                .style(highlight((group_index, None))),
                rect,
            );
            self.hit(rect, Target::Group(group_index));
        }
        let hidden = total.saturating_sub(start + visible);
        if hidden > 0 && area.height > 0 {
            let more = format!(" +{hidden} ");
            let width = crate::kit::text::width(&more) as u16;
            f.render_widget(
                Paragraph::new(more).style(Style::default().fg(crate::kit::theme::FAINT)),
                Rect::new(
                    area.right().saturating_sub(width),
                    area.bottom() - 1,
                    width,
                    1,
                ),
            );
        }
    }

    fn render_overview_connections(&self, f: &mut Frame<'_>, area: Rect, narrow: bool) {
        if area.width < 4 || area.height < 3 {
            return;
        }
        let heading = if narrow {
            t("Connections")
        } else {
            t("Live connections")
        };
        let snapshot = self.connection_snapshot();
        let title_text = snapshot.map_or_else(
            || heading.to_owned(),
            |s| format!("{heading} · {}/{}", s.connections.len(), s.active),
        );
        let focused = self.is_region_focused(focus::Region::Main);
        let title_line =
            self.connection_title_line(title_text, snapshot.is_some_and(|s| s.truncated), focused);
        let title_width = title_line.width() as u16;
        let block = crate::kit::Panel::new(title_line).focused(focused).block();
        let inner = block.inner(area);
        f.render_widget(block, area);
        self.hit(area, Target::Page(CONNECTIONS));
        self.render_border_sparkline(f, area, title_width);

        let Some(_) = snapshot else {
            let hint = format!("c {}", t("Connect").to_lowercase());
            crate::kit::widgets::empty_state(
                f,
                inner,
                t("Connections appear after connecting."),
                Some(&hint),
            );
            return;
        };
        let connections = self.connection_rows();
        if connections.is_empty() {
            crate::kit::widgets::empty_state(f, inner, t("No active connections"), None);
            return;
        }
        let footer = if inner.height >= 4 { 1 } else { 0 };
        let list = Rect::new(
            inner.x,
            inner.y,
            inner.width,
            inner.height.saturating_sub(footer),
        );
        if narrow {
            self.render_connection_rows_narrow(f, list, &connections);
        } else {
            self.render_connection_rows(f, list, &connections);
        }
        if footer > 0 {
            let text = if let Some(hint) = self.connection_pause_hint() {
                hint
            } else if narrow {
                tr!("↑↓ select · Enter expand/details · Space pause")
            } else {
                tr!(
                    "Enter expand/open · ←→ fold · Space pause · {}",
                    if self.live_state.traffic_expanded {
                        t("z collapse")
                    } else {
                        t("z chart")
                    }
                )
            };
            f.render_widget(
                Paragraph::new(Line::from(crate::theme::key_hints(&format!(" {text}")))),
                Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
            );
        }
    }

    fn render_connection_rows(&self, f: &mut Frame<'_>, area: Rect, connections: &[ConnectionRow]) {
        let visible = area.height as usize;
        let selected_key = self.selected_connection_row_key();
        let start = self.live_list_offset(
            live::Viewport::Overview,
            connections
                .iter()
                .position(|row| selected_key.as_ref() == Some(&row.key)),
            connections.len(),
            visible,
        );
        let fit = |text: String, width: usize| fit_cells(&text, width);
        let outbound_width = connections
            .iter()
            .map(|row| Line::from(row.connection.outbound.as_str()).width())
            .max()
            .unwrap_or(0)
            .clamp(6, 24);
        let host_width = (area.width as usize)
            .saturating_sub(outbound_width + 27)
            .clamp(12, 48);
        let lines: Vec<_> = connections
            .iter()
            .skip(start)
            .take(visible)
            .map(|row| {
                let c = &row.connection;
                let target = crate::kit::text::truncate_middle(&row.label(), host_width);
                let outbound = fit(c.outbound.clone(), outbound_width);
                Line::from(vec![
                    Span::raw(format!(" {} ", pad_cells(&target, host_width))),
                    Span::styled(
                        format!("{} ", pad_cells(&outbound, outbound_width)),
                        Style::default().fg(crate::theme::exit_color(&c.outbound)),
                    ),
                    Span::styled("↓ ", Style::default().fg(MUTED)),
                    Span::styled(
                        format!("{:>9}", live::bytes(c.download)),
                        crate::theme::volume_style(c.download),
                    ),
                    Span::styled("  ↑ ", Style::default().fg(MUTED)),
                    Span::styled(
                        format!("{:>9}", live::bytes(c.upload)),
                        crate::theme::volume_style(c.upload),
                    ),
                ])
                .style(crate::theme::connection_row_style(
                    selected_key.as_ref() == Some(&row.key),
                    row.fresh,
                ))
            })
            .collect();
        f.render_widget(Paragraph::new(lines), area);
        for index in 0..connections.len().saturating_sub(start).min(visible) {
            self.hit(
                Rect::new(area.x + 1, area.y + index as u16, area.width - 2, 1),
                match &connections[start + index].key {
                    ConnectionRowKey::Connection(id) => Target::Connection(*id),
                    key => Target::ConnectionRow(key.clone()),
                },
            );
        }
    }

    fn render_connection_rows_narrow(
        &self,
        f: &mut Frame<'_>,
        area: Rect,
        connections: &[ConnectionRow],
    ) {
        let visible = area.height as usize / 2;
        let selected_key = self.selected_connection_row_key();
        let start = self.live_list_offset(
            live::Viewport::Overview,
            connections
                .iter()
                .position(|row| selected_key.as_ref() == Some(&row.key)),
            connections.len(),
            visible,
        );
        let fit = |text: String, width: usize| fit_cells(&text, width);
        for (offset, row) in connections.iter().skip(start).take(visible).enumerate() {
            let c = &row.connection;
            let row_style = crate::theme::connection_row_style(
                selected_key.as_ref() == Some(&row.key),
                row.fresh,
            );
            let y = area.y + (offset * 2) as u16;
            if y + 1 >= area.bottom() {
                break;
            }
            f.render_widget(
                Paragraph::new(Line::from(Span::raw(format!(
                    " {}",
                    crate::kit::text::truncate_middle(
                        &row.label(),
                        area.width.saturating_sub(2) as usize
                    )
                ))))
                .style(row_style),
                Rect::new(area.x, y, area.width, 1),
            );
            let counters = format!("↓{}  ↑{}", live::bytes(c.download), live::bytes(c.upload));
            let counter_width = Line::from(counters.as_str()).width();
            let route_width = (area.width as usize)
                .saturating_sub(counter_width + 3)
                .max(6);
            let route = fit(format!("{} · {}", c.outbound, c.network), route_width);
            let route_spans = vec![
                Span::raw(format!(" {} ", pad_cells(&route, route_width))),
                Span::styled(
                    format!(
                        "{:>width$}",
                        format!("↓{}", live::bytes(c.download)),
                        width = counter_width.saturating_sub(
                            Line::from(format!("↑{}", live::bytes(c.upload))).width() + 2
                        )
                    ),
                    crate::theme::volume_style(c.download),
                ),
                Span::raw("  "),
                Span::styled(
                    format!("↑{}", live::bytes(c.upload)),
                    crate::theme::volume_style(c.upload),
                ),
            ];
            f.render_widget(
                Paragraph::new(Line::from(route_spans)).style(row_style),
                Rect::new(area.x, y + 1, area.width, 1),
            );
            self.hit(
                Rect::new(area.x + 1, y, area.width.saturating_sub(2), 2),
                match &row.key {
                    ConnectionRowKey::Connection(id) => Target::Connection(*id),
                    key => Target::ConnectionRow(key.clone()),
                },
            );
        }
    }

    fn render_border_sparkline(&self, f: &mut Frame<'_>, area: Rect, title_width: u16) {
        if !self.runtime_rates_available() {
            return;
        }
        let len = self.runtime.history[0]
            .len()
            .min(self.runtime.history[1].len());
        let data: Vec<u64> = (0..len)
            .map(|index| {
                self.runtime.history[0][index].saturating_add(self.runtime.history[1][index])
            })
            .collect();
        if data.len() < 2 || data.iter().all(|value| *value == 0) {
            return;
        }
        let room = area.width.saturating_sub(title_width + 6).min(24);
        if room < 8 {
            return;
        }
        let width = room as usize;
        let tail = &data[data.len().saturating_sub(width)..];
        let chart = Rect::new(
            area.right() - tail.len() as u16 - 2,
            area.y,
            tail.len() as u16,
            1,
        );
        f.render_widget(
            Sparkline::default()
                .data(tail)
                .style(Style::default().fg(Color::Cyan)),
            chart,
        );
    }

    fn render_traffic(&self, f: &mut Frame<'_>, area: Rect, row: &Row) {
        let block = crate::kit::Panel::new(format!(" {} ", t("Proxy traffic")))
            .hints(Line::from(crate::kit::theme::key_hints(&format!(
                " {} ",
                t("z collapse")
            ))))
            .block();
        let inner = block.inner(area);
        f.render_widget(block, area);
        let Some(snapshot) = self.live() else {
            let text = if row.pid.is_some() {
                t("Waiting for runtime data…")
            } else {
                t("Traffic appears after connecting.")
            };
            crate::kit::widgets::empty_state(f, inner, text, None);
            return;
        };
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(inner);
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw(format!(" {} {}", t("Active"), snapshot.active)),
                Span::styled(
                    format!(
                        "   {} ↓ {} ↑ {}",
                        t("Total"),
                        live::bytes(snapshot.proxy_download),
                        live::bytes(snapshot.proxy_upload)
                    ),
                    Style::default().fg(MUTED),
                ),
            ])),
            rows[0],
        );
        if rows[1].height == 0 {
            return;
        }
        let lanes =
            Layout::vertical([Constraint::Ratio(1, 2), Constraint::Ratio(1, 2)]).split(rows[1]);
        for (index, lane, arrow, color) in [
            (1, lanes[0], "↓", crate::kit::theme::DOWNLOAD),
            (0, lanes[1], "↑", crate::kit::theme::UPLOAD),
        ] {
            if lane.height == 0 {
                continue;
            }
            let label = if self.runtime_rates_available() {
                format!(" {arrow} {:>10}/s ", live::bytes(self.runtime.rates[index]))
            } else {
                format!(" {arrow} —/s ")
            };
            let label_width = Line::from(label.as_str()).width() as u16;
            f.render_widget(
                Paragraph::new(label)
                    .style(Style::default().fg(color).add_modifier(Modifier::BOLD)),
                Rect::new(
                    lane.x,
                    lane.y + lane.height - 1,
                    label_width.min(lane.width),
                    1,
                ),
            );
            // Newest samples sit at the right edge, like the GUI chart.
            let room = lane.width.saturating_sub(label_width + 1) as usize;
            let data: Vec<_> = self.runtime.history[index].iter().copied().collect();
            let data = &data[data.len().saturating_sub(room)..];
            let width = data.len() as u16;
            let chart = Rect::new(
                lane.right().saturating_sub(width + 1),
                lane.y,
                width,
                lane.height,
            );
            f.render_widget(
                Sparkline::default()
                    .data(data)
                    .style(Style::default().fg(color)),
                chart,
            );
        }
    }

    pub(super) fn mouse(&mut self, mouse: MouseEvent) -> Input {
        if self.overlays.monitor.is_some() {
            return Input::Idle;
        }
        if matches!(
            mouse.kind,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) {
            if self.page == shell::SETTINGS
                && self.overview_input()
                && !self.client.tasks.showing_details()
                && self.tui_viewer.is_none()
            {
                self.scroll_settings(mouse.kind == MouseEventKind::ScrollDown);
                return Input::Idle;
            }
            return self.key(event::KeyEvent::new(
                if mouse.kind == MouseEventKind::ScrollUp {
                    KeyCode::Up
                } else {
                    KeyCode::Down
                },
                KeyModifiers::NONE,
            ));
        }
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return Input::Idle;
        }
        if self.help_scroll.is_some()
            || self.prompt.is_some()
            || self.overlays.diagnostics.is_some()
            || self.overlays.explanation.is_some()
        {
            return Input::Idle;
        }
        let target = self.hits.borrow().hit(mouse.column, mouse.row).cloned();
        if self.palette.is_some() && !matches!(target, Some(Target::Palette(_))) {
            return Input::Idle;
        }
        match target {
            Some(Target::TaskDetails) => {
                self.key(event::KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE))
            }
            Some(Target::Palette(index)) => self.palette_run(index),
            Some(Target::Connect) if self.can_switch_page() => self.toggle_active(),
            Some(Target::NetTools) if self.can_switch_page() => {
                self.active_operation(super::Operation::NetTools)
            }
            Some(Target::Runtime(command)) => self.runtime_action(command),
            // The Overview unfolds groups in place; other pages open the picker.
            Some(Target::Group(index)) if self.page == super::shell::OVERVIEW => {
                self.toggle_overview_group(index);
                Input::Idle
            }
            Some(Target::OverviewMember(group, member)) => {
                self.choose_overview_member(group, member)
            }
            Some(Target::Group(index)) => {
                if self.page != PROXIES {
                    self.navigate(PROXIES);
                }
                self.live_state.group_selection = index;
                self.open_runtime_group();
                Input::Idle
            }
            Some(Target::Member(index)) => self.choose_runtime_member(index),
            Some(Target::ConnectionRow(key)) => {
                self.focus.region = focus::Region::Main;
                self.select_connection_row_key(key);
                self.toggle_connection_group();
                Input::Idle
            }
            Some(Target::DnsStatus) if self.page == shell::DNS && self.live_input() => {
                self.dns_state.status_open = true;
                self.dns_state.query_open = false;
                Input::Idle
            }
            Some(Target::DnsQueryField(field)) if self.page == shell::DNS && self.live_input() => {
                if !self.dns_state.query_open {
                    self.open_dns_query();
                }
                if field == 1 && self.dns_state.query_field == 1 {
                    self.dns_state.record =
                        (self.dns_state.record + 1) % crate::client::nettools::RECORDS.len();
                }
                self.dns_state.query_field = field;
                Input::Idle
            }
            Some(Target::DnsQueryRun) if self.page == shell::DNS && self.live_input() => {
                self.dns_state.query_field = 2;
                if self.dns_query_running() {
                    self.cancel_dns_query();
                } else {
                    self.request_dns_query();
                }
                Input::Idle
            }
            Some(Target::DnsQuery(resolver, id)) if self.can_switch_page() => {
                if self.page != shell::DNS {
                    self.navigate(shell::DNS);
                    self.dns_state.filter.clear();
                    self.dns_state.frozen = None;
                }
                self.focus.region = focus::Region::Main;
                self.dns_state.selected = Some((resolver, id));
                self.dns_state.query_open = false;
                self.open_dns_detail();
                Input::Idle
            }
            Some(Target::Connection(id)) => {
                self.focus.region = focus::Region::Main;
                self.select_connection_id(id);
                if self.page == super::shell::OVERVIEW {
                    return self.navigate(CONNECTIONS);
                }
                Input::Idle
            }
            Some(Target::Page(page)) if self.can_switch_page() => self.navigate(page),
            Some(Target::TopPage(page_id)) if self.can_switch_page() => {
                self.navigate_top_page(page_id)
            }
            Some(Target::NodeSource(path)) if self.can_switch_page() => {
                self.switch_node_source(path)
            }
            Some(Target::Setting(row, choice)) => self.click_setting(row, choice),
            Some(Target::Row(index)) => {
                self.selected_profile = index;
                Input::Idle
            }
            Some(Target::Back) => self.key(event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            _ => Input::Idle,
        }
    }
}

#[cfg(test)]
#[path = "../test/ui_dashboard_test.rs"]
mod tests;
