//! Proxies and Connections pages, driven by the active profile's runtime snapshot.
use super::connections::ConnectionRowKey;
use super::dashboard::{card, Target, BLUE, MUTED};
use super::shell::{CONNECTIONS, OVERVIEW, PROXIES};
use super::*;
pub(super) use crate::client::live::{bytes, exit_chain, rate_value};
use astra_model::runtime::Command;
#[cfg(test)]
use astra_model::runtime::Coverage;
use astra_model::runtime::Mode;
#[cfg(test)]
use astra_model::runtime::RuntimeTelemetry;
use astra_model::runtime::RuntimeView;
use astra_model::runtime::Snapshot;
use ratatui::{
    layout::Rect,
    style::Modifier,
    widgets::{Cell, Row as TableRow, Table, TableState},
};

#[derive(Default)]
pub(super) struct Viewports {
    viewports: [std::cell::Cell<usize>; 6],
    offsets: [std::cell::Cell<usize>; 6],
}

#[derive(Clone, Copy)]
pub(super) enum Viewport {
    Overview,
    OverviewGroups,
    Groups,
    Members,
    Connections,
    Details,
}

/// Latency colored like the GUI: green < 150 ms, yellow < 400 ms, red otherwise.
pub(super) fn delay_span(delay: Option<u64>, alive: Option<bool>) -> Span<'static> {
    match (alive, delay) {
        (Some(false), _) => Span::styled(t("Timeout").to_owned(), Style::default().fg(Color::Red)),
        (_, Some(ms)) => Span::styled(
            format!("{ms} ms"),
            Style::default().fg(if ms < 150 {
                Color::Green
            } else if ms < 400 {
                Color::Yellow
            } else {
                Color::Red
            }),
        ),
        _ => Span::styled("—", Style::default().fg(Color::DarkGray)),
    }
}

impl Ui {
    pub(super) fn runtime_rates_available(&self) -> bool {
        self.client.live_rates_available()
    }

    #[cfg(test)]
    pub(super) fn reset_live_identity(&mut self) {
        self.live_view = Default::default();
        self.client.reset_runtime_identity();
        self.overview_cursor = 0;
    }
    pub(super) fn accept_runtime(&mut self, name: String, snapshot: Snapshot) {
        self.accept_runtime_view(
            name,
            RuntimeView {
                snapshot,
                telemetry: None,
            },
        );
    }
    pub(super) fn accept_runtime_view(&mut self, name: String, view: RuntimeView) {
        let group = self.overview_group_cursor();
        self.client.accept_runtime_view(name, view);
        self.sync_overview_cursor(group);
    }
    pub(super) fn expire_connection_highlights(&mut self) -> bool {
        let group = self.overview_group_cursor();
        let changed = self.client.expire_connection_highlights();
        if changed {
            self.sync_overview_cursor(group);
        }
        changed
    }
    pub(super) fn toggle_live_pause(&mut self) -> Input {
        let group = self.overview_group_cursor();
        let input = self.client.toggle_live_pause();
        self.sync_overview_cursor(group);
        input
    }
    pub(super) fn open_runtime_group(&mut self) {
        self.client.open_runtime_group();
        if self.runtime_picker.is_some() {
            self.focus.region = focus::Region::Secondary;
        }
    }
    pub(super) fn select_connection_row_key(&mut self, key: ConnectionRowKey) {
        self.client.select_connection_row_key(key);
        self.sync_overview_cursor(None);
    }
    pub(super) fn select_connection(&mut self, index: usize) {
        self.client.select_connection(index);
        self.sync_overview_cursor(None);
    }
    pub(super) fn select_connection_id(&mut self, id: u64) {
        self.client.select_connection_id(id);
        self.sync_overview_cursor(None);
    }

    pub(super) fn record_live_viewport(&self, view: Viewport, rows: usize) {
        self.live_view.viewports[view as usize].set(rows);
    }
    fn live_page_size(&self, view: Viewport) -> usize {
        self.live_view.viewports[view as usize].get().max(1)
    }
    /// Retain the viewport until the selection crosses one of its edges.
    pub(super) fn live_list_offset(
        &self,
        view: Viewport,
        selected: Option<usize>,
        count: usize,
        rows: usize,
    ) -> usize {
        self.record_live_viewport(view, rows);
        let rows = rows.max(1);
        let saved = &self.live_view.offsets[view as usize];
        let mut offset = saved.get().min(count.saturating_sub(rows));
        if let Some(selected) = selected.filter(|&index| index < count) {
            if selected < offset {
                offset = selected;
            } else if selected >= offset.saturating_add(rows) {
                offset = selected + 1 - rows;
            }
        }
        saved.set(offset);
        offset
    }
    pub(super) fn overview_group_cursor(&self) -> Option<usize> {
        let count = self.connection_rows().len();
        (self.overview_cursor >= count && self.overview_cursor < self.overview_item_count.get())
            .then(|| self.overview_cursor - count)
    }
    pub(super) fn sync_overview_cursor(&mut self, group: Option<usize>) {
        if let Some(index) = self.selected_connection_row_index() {
            self.live_state.connection_selection = index;
        }
        if self.client.page == OVERVIEW {
            self.overview_cursor = group.map_or(self.live_state.connection_selection, |group| {
                self.connection_rows().len().saturating_add(group)
            });
        }
    }
    pub(super) fn live_input(&self) -> bool {
        self.active_editor().is_none()
            && self.client.viewer.is_none()
            && self.prompt.is_none()
            && self.client.overlays.diagnostics.is_none()
            && self.client.overlays.explanation.is_none()
            && self.help_scroll.is_none()
    }
    /// Runtime data of the active profile; stale data from an older process is hidden.
    /// A transport reconnect preserves the view; a different profile or host PID does not.
    pub(super) fn live_secondary_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        if self.client.page == OVERVIEW {
            return self.overview_groups_key(key);
        } else if self.client.page == CONNECTIONS {
            let page = self
                .live_page_size(Viewport::Details)
                .min(u16::MAX as usize) as u16;
            let ctrl = key.modifiers == KeyModifiers::CONTROL;
            match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    self.live_state.detail_scroll = self.live_state.detail_scroll.saturating_add(1)
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.live_state.detail_scroll = self.live_state.detail_scroll.saturating_sub(1)
                }
                KeyCode::PageDown => {
                    self.live_state.detail_scroll =
                        self.live_state.detail_scroll.saturating_add(page)
                }
                KeyCode::Char('d') if ctrl => {
                    self.live_state.detail_scroll =
                        self.live_state.detail_scroll.saturating_add(page)
                }
                KeyCode::PageUp => {
                    self.live_state.detail_scroll =
                        self.live_state.detail_scroll.saturating_sub(page)
                }
                KeyCode::Char('u') if ctrl => {
                    self.live_state.detail_scroll =
                        self.live_state.detail_scroll.saturating_sub(page)
                }
                KeyCode::Home => self.live_state.detail_scroll = 0,
                KeyCode::Enter => {
                    self.live_state.detail_open = true;
                }
                _ => return None,
            }
        } else {
            return None;
        }
        Some(Input::Idle)
    }
    /// Group column rows in display order: each group, then the nodes of the
    /// group unfolded in place.
    pub(super) fn overview_group_rows(&self) -> Vec<(usize, Option<usize>)> {
        let Some(snapshot) = self.live() else {
            return vec![];
        };
        let mut rows = vec![];
        for (index, group) in snapshot.groups.iter().enumerate() {
            rows.push((index, None));
            if self.overview_unfolded.as_deref() == Some(group.name.as_str()) {
                rows.extend((0..group.members.len()).map(|member| (index, Some(member))));
            }
        }
        rows
    }
    /// The row under the Overview group cursor.
    pub(super) fn overview_group_row(&self) -> (usize, Option<usize>) {
        let unfolded = self
            .live()
            .and_then(|s| s.groups.get(self.live_state.group_selection))
            .is_some_and(|g| self.overview_unfolded.as_deref() == Some(g.name.as_str()));
        (
            self.live_state.group_selection,
            self.overview_member.filter(|_| unfolded),
        )
    }
    fn set_overview_group_row(&mut self, (group, member): (usize, Option<usize>)) {
        self.live_state.group_selection = group;
        self.overview_member = member;
    }
    /// Unfolds a group in the Overview (or folds it again) without leaving the page.
    pub(super) fn toggle_overview_group(&mut self, index: usize) {
        let Some(name) = self
            .live()
            .and_then(|s| s.groups.get(index))
            .map(|g| g.name.clone())
        else {
            return;
        };
        self.focus.region = focus::Region::Secondary;
        self.live_state.group_selection = index;
        self.overview_member = None;
        self.overview_unfolded = if self.overview_unfolded.as_deref() == Some(name.as_str()) {
            None
        } else {
            Some(name)
        };
    }
    /// Picks a node of an Overview group and folds the group back up.
    pub(super) fn choose_overview_member(&mut self, group: usize, member: usize) -> Input {
        let Some((group_name, member_name)) = self.live().and_then(|s| {
            let g = s.groups.get(group)?;
            Some((g.name.clone(), g.members.get(member)?.name.clone()))
        }) else {
            return Input::Idle;
        };
        let input = self.client.select_proxy_member(&group_name, &member_name);
        // The Proxies page's member picker must not capture Overview keys.
        self.runtime_picker = None;
        self.focus.region = focus::Region::Secondary;
        self.live_state.group_selection = group;
        self.overview_member = None;
        self.overview_unfolded = None;
        input
    }
    /// Overview group column: ↑/↓ walk groups and unfolded nodes, → unfolds,
    /// ← folds, Enter/Space toggles a group or picks a node, t tests the group.
    fn overview_groups_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        let rows = self.overview_group_rows();
        if rows.is_empty() {
            return None;
        }
        let current = self.overview_group_row();
        let position = rows.iter().position(|row| *row == current).unwrap_or(0);
        let last = rows.len() - 1;
        let page = self.live_page_size(Viewport::OverviewGroups);
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        let step = |next: usize| Some(rows[next.min(last)]);
        let target = match key.code {
            KeyCode::Down | KeyCode::Char('j') if !ctrl => step(position + 1),
            KeyCode::Up | KeyCode::Char('k') if !ctrl => step(position.saturating_sub(1)),
            KeyCode::PageDown => step(position + page),
            KeyCode::Char('d') if ctrl => step(position + page),
            KeyCode::PageUp => step(position.saturating_sub(page)),
            KeyCode::Char('u') if ctrl => step(position.saturating_sub(page)),
            KeyCode::Home => step(0),
            KeyCode::End | KeyCode::Char('G') => step(last),
            _ => None,
        };
        if let Some(target) = target {
            self.set_overview_group_row(target);
            return Some(Input::Idle);
        }
        let (group, member) = current;
        let unfolded = self
            .live()
            .and_then(|s| s.groups.get(group))
            .is_some_and(|g| self.overview_unfolded.as_deref() == Some(g.name.as_str()));
        match (key.code, member) {
            (KeyCode::Right | KeyCode::Char('l'), None) if unfolded => {
                if rows.get(position + 1).is_some_and(|row| row.0 == group) {
                    self.overview_member = Some(0);
                }
            }
            (KeyCode::Right | KeyCode::Char('l'), None) => self.toggle_overview_group(group),
            (KeyCode::Right | KeyCode::Char('l'), Some(_)) => {}
            (KeyCode::Left | KeyCode::Char('h'), Some(_)) => {
                self.overview_member = None;
                self.overview_unfolded = None;
            }
            (KeyCode::Left | KeyCode::Char('h'), None) if unfolded => self.overview_unfolded = None,
            (KeyCode::Left | KeyCode::Char('h'), None) => {}
            (KeyCode::Enter | KeyCode::Char(' '), None) => self.toggle_overview_group(group),
            (KeyCode::Enter | KeyCode::Char(' '), Some(member)) => {
                return Some(self.choose_overview_member(group, member))
            }
            (KeyCode::Char('t'), _) => {
                let name = self.live()?.groups.get(group)?.name.clone();
                return Some(self.runtime_action(Command::TestGroup(name)));
            }
            _ => return None,
        }
        Some(Input::Idle)
    }
    pub(super) fn live_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        if self.live_state.detail_open && self.client.page == CONNECTIONS {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => {
                    self.live_state.detail_open = false;
                    return Some(Input::Idle);
                }
                KeyCode::Down | KeyCode::Char('j') if !ctrl => {
                    self.live_state.detail_scroll = self.live_state.detail_scroll.saturating_add(1);
                    return Some(Input::Idle);
                }
                KeyCode::Up | KeyCode::Char('k') if !ctrl => {
                    self.live_state.detail_scroll = self.live_state.detail_scroll.saturating_sub(1);
                    return Some(Input::Idle);
                }
                KeyCode::PageDown | KeyCode::PageUp | KeyCode::Home => {
                    return self.live_secondary_key(key)
                }
                KeyCode::Char('d' | 'u') if ctrl => return self.live_secondary_key(key),
                _ => {}
            }
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return None;
        }
        if self.runtime_picker.is_some()
            && (key.code == KeyCode::Char('/')
                || (key.code == KeyCode::Char('f')
                    && key.modifiers.contains(KeyModifiers::CONTROL)))
        {
            self.prompt(Prompt::Find(PROXIES));
            return Some(Input::Idle);
        }
        if self.runtime_picker.is_some()
            && !(ctrl && matches!(key.code, KeyCode::Char('d' | 'u')))
            && key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Some(Input::Idle);
        }
        if let Some((name, index)) = self.runtime_picker.clone() {
            let page = self.live_page_size(Viewport::Members);
            let count = self
                .live()
                .and_then(|s| s.groups.iter().find(|g| g.name == name))
                .map_or(0, |g| g.members.len());
            let mut next = index;
            match key.code {
                KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') => self.runtime_picker = None,
                KeyCode::Down | KeyCode::Char('j') => {
                    next = (index + 1).min(count.saturating_sub(1))
                }
                KeyCode::Up | KeyCode::Char('k') => next = index.saturating_sub(1),
                KeyCode::PageDown => next = (index + page).min(count.saturating_sub(1)),
                KeyCode::Char('d') if ctrl => next = (index + page).min(count.saturating_sub(1)),
                KeyCode::PageUp => next = index.saturating_sub(page),
                KeyCode::Char('u') if ctrl => next = index.saturating_sub(page),
                KeyCode::Home => next = 0,
                KeyCode::End | KeyCode::Char('G') => next = count.saturating_sub(1),
                KeyCode::Enter | KeyCode::Char(' ') => {
                    return Some(self.choose_runtime_member(index))
                }
                KeyCode::Char('t') => return Some(self.runtime_action(Command::TestGroup(name))),
                _ => return Some(Input::Idle),
            }
            if let Some((_, cursor)) = self.runtime_picker.as_mut() {
                *cursor = next;
            }
            return Some(Input::Idle);
        }
        if self.live_state.connection_filtering {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => self.live_state.connection_filtering = false,
                KeyCode::Backspace => {
                    self.live_state.connection_filter.pop();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.live_state.connection_filter.push(c)
                }
                _ => return Some(Input::Idle),
            }
            self.select_connection(0);
            return Some(Input::Idle);
        }
        // Modified shortcuts must never become unmodified network mutations.
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            if matches!(self.client.page, OVERVIEW | PROXIES | CONNECTIONS)
                && key.modifiers.contains(KeyModifiers::CONTROL)
            {
                match key.code {
                    KeyCode::Char('d') => {
                        return self
                            .live_key(event::KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE))
                    }
                    KeyCode::Char('u') => {
                        return self
                            .live_key(event::KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE))
                    }
                    _ => {}
                }
            }
            return None;
        }
        // List keys on runtime pages never fall through to other handlers.
        if self.live().is_none() && matches!(self.client.page, PROXIES | CONNECTIONS) {
            return match key.code {
                KeyCode::Up
                | KeyCode::Down
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Enter
                | KeyCode::Delete
                | KeyCode::Char('h' | 'j' | 'k' | 'l' | 'g' | 'G' | 'x' | 'X' | 't' | '/') => {
                    Some(Input::Idle)
                }
                _ => None,
            };
        }
        let snapshot = self.live()?.clone();
        if matches!(self.client.page, OVERVIEW | CONNECTIONS) {
            let group = self.overview_group_cursor();
            self.sync_overview_cursor(group);
            match key.code {
                KeyCode::Right | KeyCode::Char('l') => {
                    self.expand_connection_group();
                    return Some(Input::Idle);
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    self.collapse_connection_group();
                    return Some(Input::Idle);
                }
                KeyCode::Enter if self.toggle_connection_group() => return Some(Input::Idle),
                _ => {}
            }
        }
        if self.client.page == OVERVIEW {
            let connection_count = self.connection_rows().len();
            let page = self.live_page_size(Viewport::Overview);
            let count = self.overview_item_count.get().max(connection_count);
            // The narrow overview continues through the group panel after the connections.
            let current = if self.overview_cursor < connection_count {
                self.live_state.connection_selection
            } else {
                self.overview_cursor
            }
            .min(count.saturating_sub(1));
            let next = match key.code {
                KeyCode::Down | KeyCode::Char('j') => Some(current.saturating_add(1)),
                KeyCode::Up | KeyCode::Char('k') => Some(current.saturating_sub(1)),
                KeyCode::PageDown => Some(current.saturating_add(page)),
                KeyCode::PageUp => Some(current.saturating_sub(page)),
                KeyCode::Home => Some(0),
                KeyCode::End | KeyCode::Char('G') => Some(count.saturating_sub(1)),
                _ => None,
            };
            if let Some(next) = next {
                let next = next.min(count.saturating_sub(1));
                self.select_connection(next.min(connection_count.saturating_sub(1)));
                self.overview_cursor = next;
                if next == 0 {
                    self.live_view.offsets[Viewport::OverviewGroups as usize].set(0);
                }
                return Some(Input::Idle);
            }
            match key.code {
                KeyCode::Char('z') => {
                    self.live_state.traffic_expanded = !self.live_state.traffic_expanded;
                    return Some(Input::Idle);
                }
                KeyCode::Enter => return Some(self.navigate(CONNECTIONS)),
                KeyCode::Char(' ') => return Some(self.toggle_live_pause()),
                _ => {}
            }
        }
        match key.code {
            KeyCode::Char('m') => {
                return Some(self.runtime_action(Command::SetMode(match snapshot.mode {
                    Mode::Rule => Mode::Global,
                    Mode::Global => Mode::Direct,
                    Mode::Direct => Mode::Rule,
                })))
            }
            KeyCode::Char('S') => {
                return Some(self.runtime_action(Command::SystemProxy(!snapshot.system_proxy)))
            }
            KeyCode::Char('A') => {
                return Some(self.runtime_action(Command::AllowLan(!snapshot.allow_lan)))
            }
            KeyCode::Char('T') => return Some(self.runtime_action(Command::Tun(!snapshot.tun))),
            _ => {}
        }
        if self.client.page == PROXIES {
            let count = snapshot.groups.len();
            let page = self.live_page_size(Viewport::Groups);
            match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    self.live_state.group_selection =
                        (self.live_state.group_selection + 1).min(count.saturating_sub(1))
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.live_state.group_selection =
                        self.live_state.group_selection.saturating_sub(1)
                }
                KeyCode::Home => self.live_state.group_selection = 0,
                KeyCode::End | KeyCode::Char('G') => {
                    self.live_state.group_selection = count.saturating_sub(1)
                }
                KeyCode::PageDown => {
                    self.live_state.group_selection =
                        (self.live_state.group_selection + page).min(count.saturating_sub(1))
                }
                KeyCode::PageUp => {
                    self.live_state.group_selection =
                        self.live_state.group_selection.saturating_sub(page)
                }
                KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.open_runtime_group(),
                KeyCode::Char('t') => {
                    let group = snapshot
                        .groups
                        .get(self.live_state.group_selection)?
                        .name
                        .clone();
                    return Some(self.runtime_action(Command::TestGroup(group)));
                }
                _ => return None,
            }
            return Some(Input::Idle);
        }
        if self.client.page == CONNECTIONS {
            let page = self.live_page_size(Viewport::Connections);
            let count = self.connection_rows().len();
            match key.code {
                KeyCode::Char('/') => self.live_state.connection_filtering = true,
                KeyCode::Esc => self.live_state.connection_filter.clear(),
                KeyCode::Down | KeyCode::Char('j') => self.select_connection(
                    (self.live_state.connection_selection + 1).min(count.saturating_sub(1)),
                ),
                KeyCode::Up | KeyCode::Char('k') => {
                    self.select_connection(self.live_state.connection_selection.saturating_sub(1))
                }
                KeyCode::Home => self.select_connection(0),
                KeyCode::End | KeyCode::Char('G') => {
                    self.select_connection(count.saturating_sub(1))
                }
                KeyCode::PageDown => self.select_connection(
                    (self.live_state.connection_selection + page).min(count.saturating_sub(1)),
                ),
                KeyCode::PageUp => self
                    .select_connection(self.live_state.connection_selection.saturating_sub(page)),
                KeyCode::Enter => {
                    self.live_state.detail_open = true;
                    self.live_state.detail_scroll = 0;
                    return Some(Input::Idle);
                }
                KeyCode::Char('x') | KeyCode::Delete => {
                    let Some(id) = self.selected_connection().map(|c| c.id) else {
                        self.client.message = if matches!(
                            self.selected_connection_row_key(),
                            Some(ConnectionRowKey::Target(_))
                        ) {
                            t("Expand the group to close an individual connection").into()
                        } else {
                            t("Selected connection is not present in this sample").into()
                        };
                        return Some(Input::Idle);
                    };
                    if !self.runtime.error.is_empty()
                        || !self
                            .live()
                            .is_some_and(|s| s.connections.iter().any(|c| c.id == id))
                    {
                        self.client.message =
                            t("Connection cannot be verified in the latest sample").into();
                        return Some(Input::Idle);
                    }
                    return Some(self.runtime_action(Command::Disconnect(Some(id))));
                }
                KeyCode::Char(' ') => return Some(self.toggle_live_pause()),
                KeyCode::Char('X') => {
                    if count > 0 {
                        let row = self.active_core()?;
                        let (name, pid) = (row.instance.name.clone(), row.pid);
                        self.prompt(Prompt::CloseAll { name, pid });
                    }
                }
                _ => return None,
            }
            return Some(Input::Idle);
        }
        None
    }

    fn runtime_control_items(&self, compact: bool) -> Vec<(Line<'static>, Command)> {
        let Some(snapshot) = self.live() else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for mode in [Mode::Rule, Mode::Global, Mode::Direct] {
            let label = t(match mode {
                Mode::Rule => "Rule",
                Mode::Global => "Global",
                Mode::Direct => "Direct",
            });
            let style = crate::kit::theme::chip(snapshot.mode == mode, false);
            items.push((
                Line::styled(format!(" m {label} "), style),
                Command::SetMode(mode),
            ));
        }
        let switches = [
            (
                'S',
                if compact {
                    t("proxy")
                } else {
                    t("System proxy")
                },
                snapshot.system_proxy,
                Command::SystemProxy(!snapshot.system_proxy),
            ),
            (
                'T',
                if compact { t("TUN") } else { t("TUN · admin") },
                snapshot.tun,
                Command::Tun(!snapshot.tun),
            ),
            (
                'A',
                if compact { t("LAN") } else { t("Allow LAN") },
                snapshot.allow_lan,
                Command::AllowLan(!snapshot.allow_lan),
            ),
        ];
        for (key, label, enabled, command) in switches {
            items.push((
                Line::from(vec![
                    Span::raw(format!(" {key} {label} ")),
                    Span::styled(
                        if enabled { "●" } else { "○" },
                        Style::default().fg(if enabled { Color::Green } else { MUTED }),
                    ),
                    Span::raw(" "),
                ])
                .style(if enabled {
                    Style::default().add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(MUTED)
                }),
                command,
            ));
        }
        items
    }

    fn runtime_control_actions(&self) -> Vec<(&'static str, Target)> {
        let Some(row) = self.active_core() else {
            return Vec::new();
        };
        vec![
            (t("N Network tools"), Target::NetTools),
            (
                t(if row.pid.is_some() {
                    "c Disconnect"
                } else {
                    "c Connect"
                }),
                Target::Connect,
            ),
        ]
    }

    fn live_egress_summary(&self) -> Option<String> {
        let _ = self.live()?;
        let egress = self.runtime.telemetry.as_ref()?.egress.as_deref()?;
        let mode = match egress.mode.as_str() {
            "auto" => t("自动识别"),
            "system" => t("跟随系统路由"),
            "manual" => t("指定网卡"),
            other => other,
        };
        let mut parts = Vec::new();
        if !mode.is_empty() {
            parts.push(mode.to_owned());
        }
        let nic = egress
            .interface
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|iface| {
                match egress
                    .friendly_name
                    .as_deref()
                    .filter(|f| !f.is_empty() && !f.eq_ignore_ascii_case(iface))
                {
                    Some(friendly) => format!("{friendly} ({iface})"),
                    None => iface.to_owned(),
                }
            })
            .or_else(|| {
                egress
                    .configured_interface
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            });
        if let Some(nic) = nic {
            parts.push(nic);
        }
        let gateways: Vec<&str> = [egress.gateway.as_deref(), egress.gateway6.as_deref()]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect();
        if !gateways.is_empty() {
            parts.push(format!("{} {}", t("网关"), gateways.join(", ")));
        }
        (!parts.is_empty()).then(|| format!(" {}: {}", t("出口网卡"), parts.join(" · ")))
    }

    fn runtime_actions_second_row(&self, inner_width: usize) -> bool {
        let items = self.runtime_control_items(inner_width < 90);
        let controls_width = items.iter().map(|(line, _)| line.width()).sum::<usize>()
            + items.len().saturating_sub(1);
        let actions = self.runtime_control_actions();
        let actions_width = actions
            .iter()
            .map(|(label, _)| Line::from(*label).width() + 2)
            .sum::<usize>()
            + actions.len().saturating_sub(1);
        !items.is_empty() && controls_width + 2 + actions_width > inner_width
    }

    pub(super) fn runtime_controls_height(&self, width: u16) -> u16 {
        if self.active_core().is_none() {
            return 0;
        }
        let inner_width = width.saturating_sub(2) as usize;
        let second_row = self.runtime_actions_second_row(inner_width);
        let has_egress = self.live_egress_summary().is_some();
        3 + u16::from(second_row) + u16::from(has_egress)
    }

    /// Mode switches stay left; profile actions occupy the right edge of Controls.
    pub(super) fn render_runtime_modes(&self, f: &mut Frame<'_>, area: Rect) {
        if self.active_core().is_none() || area.width < 4 || area.height < 3 {
            return;
        }
        let block = self.focused_card("Controls", focus::Region::Controls);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.is_empty() {
            return;
        }
        let items = self.runtime_control_items(inner.width < 90);
        let action_index = items.len();
        let actions = self.runtime_control_actions();
        let second_row =
            self.runtime_actions_second_row(inner.width as usize) && inner.height > 1;
        let action_y = inner.y + u16::from(second_row);
        let mut action_left = inner.right();
        for (index, (label, target)) in actions.into_iter().enumerate().rev() {
            let width = (Line::from(label).width() + 2) as u16;
            if action_left.saturating_sub(inner.x) < width {
                continue;
            }
            let rect = Rect::new(action_left - width, action_y, width, 1);
            let focused = self.focus.region == focus::Region::Controls
                && self.focus.cursor == action_index + index;
            let style = crate::kit::theme::button(true, focused);
            f.render_widget(Paragraph::new(format!(" {label} ")).style(style), rect);
            self.hit(rect, target);
            action_left = rect.x.saturating_sub(1).max(inner.x);
        }
        let controls_right = if second_row {
            inner.right()
        } else {
            action_left.saturating_sub(1).max(inner.x)
        };
        let mut x = inner.x;
        for (index, (mut line, command)) in items.into_iter().enumerate() {
            let width = line.width() as u16;
            if x.saturating_add(width) > controls_right {
                break;
            }
            if self.focus.region == focus::Region::Controls && self.focus.cursor == index {
                line.style = line
                    .style
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
            }
            let rect = Rect::new(x, inner.y, width, 1);
            f.render_widget(Paragraph::new(line), rect);
            self.hit(rect, Target::Runtime(command));
            x = x.saturating_add(width + 1);
        }
        if let Some(summary) = self.live_egress_summary() {
            let egress_y = action_y + 1;
            if egress_y < inner.bottom() {
                let text = crate::kit::text::truncate_cells(&summary, inner.width as usize, "…");
                f.render_widget(
                    Paragraph::new(Span::styled(text, Style::default().fg(MUTED))),
                    Rect::new(inner.x, egress_y, inner.width, 1),
                );
            }
        }
    }

    fn render_not_live(&self, f: &mut Frame<'_>, area: Rect, title: &str) {
        let (text, hint) = match self.active_core() {
            None => (
                t("No profile yet · 7 then n to create one").to_owned(),
                None,
            ),
            Some(row) if row.pid.is_none() => (
                tr!("{} is not connected · c connect", row.instance.name),
                None,
            ),
            Some(_) => (
                if self.client.runtime.error.is_empty() {
                    t("Waiting for runtime data…").to_owned()
                } else {
                    format!(
                        "{}\n{}",
                        t("Waiting for runtime data…"),
                        self.client.runtime.error
                    )
                },
                None,
            ),
        };
        let inner = crate::kit::Panel::new(format!(" {} ", t(title))).render(f, area);
        crate::kit::widgets::empty_state(f, inner, &text, hint);
    }

    fn traffic_volume_style(value: u64, accent: Color) -> Style {
        if value >= 1024 * 1024 {
            crate::theme::volume_style(value).fg(accent)
        } else {
            crate::theme::volume_style(value)
        }
    }

    /// Groups on the left, members of the focused group on the right.
    pub(super) fn render_live_groups(&self, f: &mut Frame<'_>, area: Rect) {
        self.record_live_viewport(Viewport::Groups, 0);
        self.record_live_viewport(Viewport::Members, 0);
        let Some(snapshot) = self.live() else {
            self.render_not_live(f, area, "Proxy groups");
            return;
        };
        let wide = crate::kit::layout::Width::of(area.width) >= crate::kit::layout::Width::Medium;
        let columns = if wide {
            Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).split(area)
        } else if self.runtime_picker.is_some() {
            Layout::horizontal([Constraint::Length(0), Constraint::Min(0)]).split(area)
        } else {
            Layout::horizontal([Constraint::Min(0), Constraint::Length(0)]).split(area)
        };
        let focus_members = self.runtime_picker.is_some();
        let items: Vec<_> = snapshot
            .groups
            .iter()
            .map(|group| {
                let mut header = vec![
                    Span::styled(
                        format!(" {}", group.name),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(
                            "  {}",
                            t(if group.mode == "select" {
                                "manual"
                            } else {
                                "auto"
                            })
                        ),
                        Style::default().fg(crate::kit::theme::FAINT),
                    ),
                ];
                if group.testing {
                    header.push(Span::styled(" · ", crate::kit::theme::separator()));
                    header.push(Span::styled(
                        format!("{} {}", self.spinner(), t("Testing…")),
                        Style::default().fg(crate::theme::Tone::Warning.color()),
                    ));
                }
                ListItem::new(vec![
                    Line::from(header),
                    Line::styled(
                        format!("   → {}", group.selected.as_deref().unwrap_or("—")),
                        Style::default().fg(MUTED),
                    ),
                ])
            })
            .collect();
        let mut state = ListState::default().with_selected(
            (!items.is_empty()).then_some(
                self.live_state
                    .group_selection
                    .min(items.len().saturating_sub(1)),
            ),
        );
        let groups_area = columns[0];
        self.record_live_viewport(
            Viewport::Groups,
            if groups_area.width > 0 {
                groups_area.height.saturating_sub(2) as usize / 2
            } else {
                0
            },
        );
        if groups_area.width > 0 {
            *state.offset_mut() = self.live_list_offset(
                Viewport::Groups,
                state.selected(),
                snapshot.groups.len(),
                groups_area.height.saturating_sub(2) as usize / 2,
            );
            let groups_title = tr!("Proxy groups · {}", snapshot.groups.len());
            let groups_block = crate::kit::Panel::new(format!(" {groups_title} "))
                .focused(self.is_region_focused(focus::Region::Main))
                .block()
                .border_style(self.focus_border(
                    focus::Region::Main,
                    if focus_members {
                        crate::kit::theme::FAINT
                    } else {
                        BLUE
                    },
                ));
            f.render_stateful_widget(
                List::new(items)
                    .block(groups_block)
                    .highlight_style(if focus_members {
                        crate::theme::selected_inactive()
                    } else {
                        crate::theme::selected()
                    })
                    .highlight_symbol("› "),
                groups_area,
                &mut state,
            );
            let rows = crate::kit::RenderedRows::fixed(
                card("").inner(groups_area),
                state.offset(),
                snapshot.groups.len(),
                2,
            );
            self.record_live_viewport(Viewport::Groups, rows.visible_capacity);
            self.hits.borrow_mut().bind_rows(&rows, Target::Group);
        }
        let members_area = columns[1];
        self.record_live_viewport(
            Viewport::Members,
            if members_area.width > 0 {
                members_area.height.saturating_sub(2) as usize
            } else {
                0
            },
        );
        let Some(group) = snapshot.groups.get(self.live_state.group_selection) else {
            return;
        };
        if members_area.width == 0 {
            return;
        }
        let cursor = self
            .runtime_picker
            .as_ref()
            .filter(|(name, _)| name == &group.name)
            .map(|(_, index)| *index);
        let delay_width = group
            .members
            .iter()
            .map(|member| delay_span(member.delay_ms, member.alive).width())
            .max()
            .unwrap_or(1)
            .max(1);
        let inner_width = members_area
            .width
            .saturating_sub(2 + u16::from(cursor.is_some())) as usize;
        let name_cols = inner_width.saturating_sub(3 + 1 + delay_width).clamp(1, 28);
        let items: Vec<_> = group
            .members
            .iter()
            .map(|member| {
                let chosen = group.selected.as_ref() == Some(&member.name);
                ListItem::new(Line::from(vec![
                    Span::styled(
                        if chosen { " ● " } else { " ○ " },
                        Style::default().fg(if chosen {
                            BLUE
                        } else {
                            crate::kit::theme::FAINT
                        }),
                    ),
                    Span::styled(
                        format!("{} ", crate::kit::text::fit_column(&member.name, name_cols)),
                        if chosen {
                            Style::default().add_modifier(Modifier::BOLD)
                        } else {
                            Style::default()
                        },
                    ),
                    delay_span(member.delay_ms, member.alive),
                ]))
            })
            .collect();
        let mut state = ListState::default()
            .with_selected(cursor.map(|c| c.min(items.len().saturating_sub(1))));
        *state.offset_mut() = self.live_list_offset(
            Viewport::Members,
            state.selected(),
            group.members.len(),
            members_area.height.saturating_sub(2) as usize,
        );
        let sep = if wide { "·" } else { "›" };
        let title = format!(
            "{} {sep} {}",
            group.name,
            t(if group.mode == "select" {
                "Enter selects"
            } else {
                "chosen by latency"
            })
        );
        let title_width = crate::kit::text::width(&title) as u16;
        let members_block = crate::kit::Panel::new(format!(" {title} "))
            .focused(self.is_region_focused(focus::Region::Secondary))
            .block()
            .border_style(self.focus_border(
                focus::Region::Secondary,
                if focus_members {
                    BLUE
                } else {
                    crate::kit::theme::FAINT
                },
            ));
        f.render_stateful_widget(
            List::new(items)
                .block(members_block)
                .highlight_style(crate::theme::selected())
                .highlight_symbol("›"),
            members_area,
            &mut state,
        );
        let test_label = t("t Test");
        let test_width = (crate::kit::text::width(test_label) + 2) as u16;
        if members_area.width >= title_width.saturating_add(14)
            && members_area.width > test_width.saturating_add(2)
        {
            self.button(
                f,
                Rect::new(
                    members_area.right().saturating_sub(test_width + 2),
                    members_area.y,
                    test_width,
                    1,
                ),
                "t Test",
                Target::Runtime(Command::TestGroup(group.name.clone())),
            );
        }
        let rows = crate::kit::RenderedRows::fixed(
            card("").inner(members_area),
            state.offset(),
            group.members.len(),
            1,
        );
        self.record_live_viewport(Viewport::Members, rows.visible_capacity);
        self.hits.borrow_mut().bind_rows(&rows, Target::Member);
    }

    /// Connection table with a detail pane for the selected row.
    pub(super) fn render_connections(&self, f: &mut Frame<'_>, area: Rect) {
        self.record_live_viewport(Viewport::Connections, 0);
        self.record_live_viewport(Viewport::Details, 0);
        let Some(snapshot) = self.connection_snapshot() else {
            self.render_not_live(f, area, "Connections");
            return;
        };
        let connections = self.connection_rows();
        let selected_key = self.selected_connection_row_key();
        let selected_index = connections
            .iter()
            .position(|r| Some(&r.key) == selected_key.as_ref());
        let selected_row = selected_index.and_then(|index| connections.get(index));
        let selected = selected_row.map(|row| &row.connection);
        if self.live_state.detail_open {
            self.record_live_viewport(Viewport::Details, area.height.saturating_sub(2) as usize);
            let label_width = [
                t("Target"),
                t("Exit"),
                t("Network"),
                t("Source"),
                t("Upload"),
                t("Download"),
                t("Elapsed"),
                t("Worker generation"),
            ]
            .iter()
            .map(|label| crate::kit::text::width(label))
            .max()
            .unwrap_or(0)
                + 2;
            let mut lines = Vec::new();
            if let Some(c) = selected {
                lines.push(crate::kit::widgets::key_value(
                    t("Target"),
                    vec![Span::raw(format!("{}:{}", c.host, c.port))],
                    label_width,
                ));
                lines.push(crate::kit::widgets::key_value(
                    t("Exit"),
                    vec![Span::styled(
                        c.outbound.clone(),
                        Style::default().fg(crate::theme::exit_color(&c.outbound)),
                    )],
                    label_width,
                ));
                lines.push(crate::kit::widgets::key_value(
                    t("Network"),
                    vec![
                        Span::styled(
                            c.network.clone(),
                            Style::default().fg(crate::theme::network_color(&c.network)),
                        ),
                        Span::styled(" · ", crate::kit::theme::separator()),
                        Span::raw(c.inbound.clone()),
                    ],
                    label_width,
                ));
                lines.push(crate::kit::widgets::key_value(
                    t("Source"),
                    vec![Span::raw(c.source.as_deref().unwrap_or("—").to_owned())],
                    label_width,
                ));
                lines.push(crate::kit::widgets::key_value(
                    t("Upload"),
                    vec![Span::styled(
                        bytes(c.upload),
                        Self::traffic_volume_style(c.upload, crate::kit::theme::UPLOAD),
                    )],
                    label_width,
                ));
                lines.push(crate::kit::widgets::key_value(
                    t("Download"),
                    vec![Span::styled(
                        bytes(c.download),
                        Self::traffic_volume_style(c.download, crate::kit::theme::DOWNLOAD),
                    )],
                    label_width,
                ));
                lines.push(crate::kit::widgets::key_value(
                    t("Elapsed"),
                    vec![Span::raw(crate::client::format::duration(
                        c.elapsed_ms / 1000,
                    ))],
                    label_width,
                ));
                if let Some(generation) = self
                    .live_state
                    .frozen_telemetry
                    .as_ref()
                    .or(self.runtime.telemetry.as_ref())
                    .and_then(|m| m.connection_generations.get(&c.id))
                {
                    lines.push(crate::kit::widgets::key_value(
                        t("Worker generation"),
                        vec![Span::raw(generation.to_string())],
                        label_width,
                    ));
                }
            } else {
                lines.push(Line::styled(
                    t("Selected connection is not present in this sample").to_owned(),
                    Style::default().fg(crate::theme::Tone::Warning.color()),
                ));
            }
            if let Some(hint) = self.connection_pause_hint() {
                lines.push(Line::from(crate::kit::theme::key_hints(&hint)));
            }
            lines.push(Line::styled(
                self.runtime_health(),
                Style::default().fg(MUTED),
            ));
            let hints = crate::kit::theme::key_hints_fit(
                &format!(" {} ", t("↑↓ scroll · Esc back")),
                area.width.saturating_sub(2) as usize,
                t("F1 more"),
            );
            let block = crate::kit::Panel::new(format!(" {} ", t("Connection details")))
                .focused(true)
                .hints(Line::from(hints))
                .block();
            f.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .scroll((self.live_state.detail_scroll, 0))
                    .block(block),
                area,
            );
            return;
        }
        let width_tier = crate::kit::layout::Width::of(area.width);
        if width_tier == crate::kit::layout::Width::Narrow {
            self.record_live_viewport(
                Viewport::Connections,
                area.height.saturating_sub(2) as usize / 2,
            );
            let host_cols = area.width.saturating_sub(4) as usize;
            let items: Vec<_> = connections
                .iter()
                .map(|row| {
                    let c = &row.connection;
                    ListItem::new(vec![
                        Line::raw(crate::kit::text::truncate_middle(&row.label(), host_cols)),
                        Line::from(vec![
                            Span::styled(
                                c.outbound.clone(),
                                Style::default().fg(crate::theme::exit_color(&c.outbound)),
                            ),
                            Span::styled(" · ", crate::kit::theme::separator()),
                            Span::styled(
                                c.network.clone(),
                                Style::default().fg(crate::theme::network_color(&c.network)),
                            ),
                            Span::styled(" · ", crate::kit::theme::separator()),
                            Span::styled(
                                format!("↑{}", bytes(c.upload)),
                                Self::traffic_volume_style(c.upload, crate::kit::theme::UPLOAD),
                            ),
                            Span::raw(" "),
                            Span::styled(
                                format!("↓{}", bytes(c.download)),
                                Self::traffic_volume_style(c.download, crate::kit::theme::DOWNLOAD),
                            ),
                        ]),
                    ])
                    .style(crate::theme::connection_row_style(
                        Some(&row.key) == selected_key.as_ref(),
                        row.fresh,
                    ))
                })
                .collect();
            let focused = self.is_region_focused(focus::Region::Main);
            let title_line = self.connection_title_line(
                format!(
                    "{} {}/{}",
                    t("Connections"),
                    self.visible_connections().len(),
                    snapshot.active,
                ),
                snapshot.truncated,
                focused,
            );
            let mut state = ListState::default().with_selected(selected_index);
            *state.offset_mut() = self.live_list_offset(
                Viewport::Connections,
                state.selected(),
                connections.len(),
                area.height.saturating_sub(2) as usize / 2,
            );
            let hint = if selected.is_none() && self.live_state.selected.is_some() {
                t("Selection not in sample · ↑↓ choose another").to_owned()
            } else {
                self.connection_pause_hint()
                    .unwrap_or_else(|| t("←→ fold/unfold · Enter open · Space pause").to_owned())
            };
            let hints = crate::kit::theme::key_hints_fit(
                &format!(" {hint} "),
                area.width.saturating_sub(2) as usize,
                t("F1 more"),
            );
            let block = crate::kit::Panel::new(title_line)
                .focused(focused)
                .hints(Line::from(hints))
                .block();
            let empty = items.is_empty();
            f.render_stateful_widget(
                List::new(items)
                    .highlight_style(Style::default())
                    .highlight_symbol("› ")
                    .block(block),
                area,
                &mut state,
            );
            if empty {
                crate::kit::widgets::empty_state(
                    f,
                    card("").inner(area),
                    if snapshot.truncated {
                        t("No matches in the loaded sample")
                    } else {
                        t("No matching connections")
                    },
                    None,
                );
            }
            let rows = crate::kit::RenderedRows::fixed(
                card("").inner(area),
                state.offset(),
                connections.len(),
                2,
            );
            self.hits
                .borrow_mut()
                .bind_rows(&rows, |index| match &connections[index].key {
                    ConnectionRowKey::Connection(id) => Target::Connection(*id),
                    key => Target::ConnectionRow(key.clone()),
                });
            return;
        }
        let (table_area, detail_area) = if width_tier == crate::kit::layout::Width::Wide {
            let split =
                Layout::horizontal([Constraint::Min(0), Constraint::Length(38)]).split(area);
            (split[0], Some(split[1]))
        } else if area.height >= 20 {
            let split = Layout::vertical([Constraint::Min(0), Constraint::Length(6)]).split(area);
            (split[0], Some(split[1]))
        } else {
            (area, None)
        };
        self.record_live_viewport(
            Viewport::Connections,
            table_area.height.saturating_sub(3) as usize,
        );
        self.record_live_viewport(
            Viewport::Details,
            detail_area.map_or(0, |area| area.height.saturating_sub(2) as usize),
        );
        let header_style = Style::default().fg(MUTED).add_modifier(Modifier::BOLD);
        let header = TableRow::new([
            Cell::from(t("Target")).style(header_style),
            Cell::from(t("Network")).style(header_style),
            Cell::from(t("Exit")).style(header_style),
            Cell::from(Line::from("↑").alignment(ratatui::layout::Alignment::Right))
                .style(header_style),
            Cell::from(Line::from("↓").alignment(ratatui::layout::Alignment::Right))
                .style(header_style),
            Cell::from(Line::from(t("Time")).alignment(ratatui::layout::Alignment::Right))
                .style(header_style),
        ]);
        let muted = Style::default().fg(MUTED);
        let rows: Vec<_> = connections
            .iter()
            .map(|row| {
                let c = &row.connection;
                let label = row.label();
                let port = format!(":{}", c.port);
                let split = label.rfind(&port).unwrap_or(label.len());
                let mut target = crate::theme::mark_matches(
                    &label[..split],
                    &self.live_state.connection_filter,
                    Style::default(),
                );
                if split < label.len() {
                    target.push(Span::styled(port.clone(), muted));
                    target.extend(crate::theme::mark_matches(
                        &label[split + port.len()..],
                        &self.live_state.connection_filter,
                        Style::default(),
                    ));
                }
                TableRow::new(vec![
                    Cell::from(Line::from(target)),
                    Cell::from(Line::from(vec![
                        Span::styled(
                            c.network.clone(),
                            Style::default().fg(crate::theme::network_color(&c.network)),
                        ),
                        Span::styled(format!(" · {}", c.inbound), muted),
                    ])),
                    Cell::from(Line::from(crate::theme::mark_matches(
                        &c.outbound,
                        &self.live_state.connection_filter,
                        Style::default().fg(crate::theme::exit_color(&c.outbound)),
                    ))),
                    Cell::from(
                        Line::from(bytes(c.upload)).alignment(ratatui::layout::Alignment::Right),
                    )
                    .style(Self::traffic_volume_style(
                        c.upload,
                        crate::kit::theme::UPLOAD,
                    )),
                    Cell::from(
                        Line::from(bytes(c.download)).alignment(ratatui::layout::Alignment::Right),
                    )
                    .style(Self::traffic_volume_style(
                        c.download,
                        crate::kit::theme::DOWNLOAD,
                    )),
                    Cell::from(
                        Line::from(crate::client::format::duration(c.elapsed_ms / 1000))
                            .alignment(ratatui::layout::Alignment::Right),
                    )
                    .style(muted),
                ])
                .style(crate::theme::connection_row_style(
                    Some(&row.key) == selected_key.as_ref(),
                    row.fresh,
                ))
            })
            .collect();
        let focused = self.is_region_focused(focus::Region::Main);
        let title_line = self.connection_title_line(
            format!(
                "{} {}/{} · {} {}",
                t("Active"),
                snapshot.connections.len(),
                snapshot.active,
                t("Total"),
                snapshot.total,
            ),
            snapshot.truncated,
            focused,
        );
        let title_width = title_line.width() as u16;
        let footer = Line::from(
            if let Some(hint) = self
                .connection_pause_hint()
                .filter(|_| !self.live_state.connection_filtering)
            {
                crate::theme::key_hints(&hint)
            } else if self.live_state.connection_filtering {
                vec![
                    Span::styled(
                        format!(" /{}▏", self.live_state.connection_filter),
                        crate::theme::matched(),
                    ),
                    Span::styled(" · Enter ", muted),
                ]
            } else if self.live_state.connection_filter.is_empty() {
                let mut spans = crate::theme::key_hints(&format!(
                    " {}",
                    t("←→ fold/unfold · / filter · x close · X close all")
                ));
                spans.push(Span::raw(" "));
                spans
            } else {
                vec![
                    Span::styled(format!(" {} ", t("Filter")), muted),
                    Span::styled(
                        format!("“{}”", self.live_state.connection_filter),
                        crate::theme::matched(),
                    ),
                    Span::styled(format!(" · Esc {} ", t("clear")), muted),
                ]
            },
        );
        let empty = rows.is_empty();
        let mut state = TableState::default().with_selected(selected_index);
        *state.offset_mut() = self.live_list_offset(
            Viewport::Connections,
            state.selected(),
            connections.len(),
            table_area.height.saturating_sub(3) as usize,
        );
        let table_block = crate::kit::Panel::new(title_line)
            .focused(focused)
            .hints(footer)
            .block();
        f.render_stateful_widget(
            Table::new(
                rows,
                [
                    Constraint::Min(18),
                    Constraint::Length(14),
                    Constraint::Min(10),
                    Constraint::Length(10),
                    Constraint::Length(10),
                    Constraint::Length(7),
                ],
            )
            .header(header)
            .block(table_block)
            .row_highlight_style(Style::default()),
            table_area,
            &mut state,
        );
        if empty {
            crate::kit::widgets::empty_state(
                f,
                table_area.inner(ratatui::layout::Margin::new(1, 2)),
                if snapshot.truncated {
                    t("No matches in the loaded sample")
                } else {
                    t("No matching connections")
                },
                None,
            );
        }
        let body = card("").inner(table_area);
        let content = Rect::new(
            body.x,
            body.y.saturating_add(1),
            body.width,
            body.height.saturating_sub(1),
        );
        let geometry =
            crate::kit::RenderedRows::fixed(content, state.offset(), connections.len(), 1);
        self.record_live_viewport(Viewport::Connections, geometry.visible_capacity);
        self.hits
            .borrow_mut()
            .bind_rows(&geometry, |index| match &connections[index].key {
                ConnectionRowKey::Connection(id) => Target::Connection(*id),
                key => Target::ConnectionRow(key.clone()),
            });
        let close_label = t("X Close all");
        let close_width = (crate::kit::text::width(close_label) + 2) as u16;
        if table_area.width >= title_width.saturating_add(17)
            && table_area.width > close_width.saturating_add(2)
        {
            self.button(
                f,
                Rect::new(
                    table_area.right().saturating_sub(close_width + 2),
                    table_area.y,
                    close_width,
                    1,
                ),
                "X Close all",
                Target::Runtime(Command::Disconnect(None)),
            );
        }
        if let (Some(detail), Some(c)) = (detail_area, selected) {
            let lines = vec![
                Line::from(vec![
                    Span::styled(format!("{} ", t("Target")), Style::default().fg(MUTED)),
                    Span::raw(format!("{}:{}", c.host, c.port)),
                ]),
                Line::from(vec![
                    Span::styled(format!("{} ", t("Exit")), Style::default().fg(MUTED)),
                    Span::styled(
                        c.outbound.clone(),
                        Style::default().fg(crate::theme::exit_color(&c.outbound)),
                    ),
                ]),
                Line::raw(format!(
                    "{} · {} · {}",
                    c.network,
                    c.inbound,
                    c.source.as_deref().unwrap_or("—")
                )),
                Line::from(vec![
                    Span::styled(
                        format!("↑ {}", bytes(c.upload)),
                        Self::traffic_volume_style(c.upload, crate::kit::theme::UPLOAD),
                    ),
                    Span::raw("  "),
                    Span::styled(
                        format!("↓ {}", bytes(c.download)),
                        Self::traffic_volume_style(c.download, crate::kit::theme::DOWNLOAD),
                    ),
                    Span::styled(
                        format!("  {}", crate::client::format::duration(c.elapsed_ms / 1000)),
                        muted,
                    ),
                ]),
                Line::from(crate::kit::theme::key_hints(
                    if selected_row.is_some_and(|r| r.is_group()) {
                        t("←→ fold/unfold · totals for this target")
                    } else {
                        t("x close · 5 then t explains a route")
                    },
                )),
            ];
            f.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .scroll((self.live_state.detail_scroll, 0))
                    .block(self.focused_card("Details", focus::Region::Secondary)),
                detail,
            );
        }
        if selected.is_none() && self.live_state.selected.is_some() {
            f.render_widget(
                Paragraph::new(t("Selected connection is not present in this sample"))
                    .style(Style::default().fg(Color::Yellow)),
                Rect::new(
                    table_area.x + 1,
                    table_area.y,
                    table_area.width.saturating_sub(2),
                    1,
                ),
            );
        }
    }
}

#[cfg(test)]
#[path = "../test/ui_live_test.rs"]
mod tests;
