//! Shared responsive shell frame: AppHeader, TabBar/Sidebar, Banner, StatusBar, Palette, and Mouse HitMap (DESIGN.md §4 & §5.1).
use super::*;
use crate::client::layout::PageId;
use crate::client::live::ConnNetFilter;
use crate::client::palette::Entry;
use crate::client::preferences::NavStyle;
use crate::kit::chrome::{
    render_banner, render_header, render_sidebar, render_status_bar, render_tab_bar, HeaderModel,
    MiniProfileStatus, NavItem, StatusLeft,
};
use crate::kit::layout::Width;
use crate::kit::overlay::{palette_rect, render_overlay_box};
use crate::kit::text;
use crate::kit::theme::Tone;
use crate::kit::tokens::{self, Role};
use astra_model::runtime::Mode;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{layout::Rect, style::Modifier};

pub use crate::client::navigation::{
    CONNECTIONS, DIAGNOSTICS, DNS, LOGS, MONITOR, OVERVIEW, PROFILES, PROXIES, RULES, SETTINGS,
};

/// Clickable UI hit target registered per frame in `Ui::hits`.
#[derive(Clone, Debug)]
pub(super) enum Target {
    TopPage(PageId),
    Segment(usize),
    OverviewGroup(usize),
    OverviewMode(Mode),
    OverviewToggle(u8), // 0=sys, 1=tun, 2=lan
    ProxyGroup(usize),
    ProxyMember(usize),
    ProxySource(usize),
    ConnectionRow(usize),
    ConnNetChip(ConnNetFilter),
    CloseAllConns,
    DnsRow(usize),
    RuleRow(usize),
    ProfileRow(usize),
    HealthRow(usize),
    NetToolPick(usize),
    SettingsCategory(usize),
    SettingsRow(usize),
    Palette(usize),
    DialogCancel,
    DialogConfirm,
    TaskDetails,
    Back,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) enum PaletteFocus {
    #[default]
    Search,
    List,
}

#[derive(Clone)]
pub(super) struct Palette {
    pub(super) query: String,
    pub(super) cursor: usize,
    pub(super) selected: usize,
    pub(super) focus: PaletteFocus,
    pub(super) viewport_height: std::cell::Cell<u16>,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            query: String::new(),
            cursor: 0,
            selected: 0,
            focus: PaletteFocus::Search,
            viewport_height: std::cell::Cell::new(1),
        }
    }
}

impl Palette {
    pub(super) fn with_prefix(prefix: &str) -> Self {
        let len = prefix.chars().count();
        Self {
            query: prefix.to_owned(),
            cursor: len,
            selected: 0,
            focus: PaletteFocus::Search,
            viewport_height: std::cell::Cell::new(1),
        }
    }

    fn byte(&self) -> usize {
        self.query
            .char_indices()
            .nth(self.cursor)
            .map_or(self.query.len(), |(index, _)| index)
    }

    pub(super) fn insert(&mut self, text_in: &str) {
        self.focus = PaletteFocus::Search;
        let clean: String = text_in.chars().filter(|c| !c.is_control()).collect();
        self.query.insert_str(self.byte(), &clean);
        self.cursor += clean.chars().count();
        self.selected = 0;
    }
}

pub(super) fn mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Rule => t("Rule"),
        Mode::Global => t("Global"),
        Mode::Direct => t("Direct"),
    }
}

pub(super) fn state_label(state: &str) -> &'static str {
    if state == "Running" {
        t("Running")
    } else if state == "Starting" {
        t("Starting")
    } else if state == "Stopping" {
        t("Stopping")
    } else if state == "Unresponsive" || state.starts_with("Exited") || state.starts_with("Failed")
    {
        t("Error")
    } else {
        t("Stopped")
    }
}

impl Ui {
    pub(super) fn hit(&self, area: Rect, target: Target) {
        self.hits.borrow_mut().insert(area, target);
    }

    fn palette_matches(&self) -> Vec<Entry> {
        let query = self.palette.as_ref().map_or("", |p| p.query.as_str());
        self.client.palette_matches_for_page(query, self.page)
    }

    pub(super) fn visible_main_pages(&self) -> Vec<PageId> {
        self.client
            .visible_pages()
            .into_iter()
            .filter(|&p| p != PageId::Settings)
            .collect()
    }

    pub(super) fn palette_run(&mut self, index: usize) -> Input {
        let Some(entry) = self.palette_matches().into_iter().nth(index) else {
            return Input::Idle;
        };
        if entry.unavailable.is_some() {
            return self.client.run_palette_entry(entry);
        }
        self.palette = None;
        self.focus = Default::default();
        let prev_page = self.page;
        let prev_prefs = self.client.preferences.clone();
        let input = match self.client.run_palette_entry(entry) {
            Input::Frontend(id) => self.run_command(id),
            input => input,
        };
        self.apply_preferences(Some(&prev_prefs));
        if prev_page != self.page && self.page == SETTINGS {
            self.previous_page = prev_page;
        }
        if prev_page != self.page {
            self.rule_sim_focus = false;
        }
        input
    }

    /// Page switching is allowed whenever no dialog, editor or text input owns the keyboard.
    pub(super) fn can_switch_page(&self) -> bool {
        !self.text_input_active()
            && self.editor.is_none()
            && self.prompt.is_none()
            && !self.wizard.open
            && !self.proxies.chain_editor.open
            && !self.persistent_rollback.picker_open
            && self.overlays.explanation.is_none()
            && self.help_scroll.is_none()
            && self.palette.is_none()
    }

    pub(super) fn navigate_number_key(&mut self, zero_based: usize) -> Input {
        let pages = self.visible_main_pages();
        if let Some(&page_id) = pages.get(zero_based) {
            self.navigate_top_page_ui(page_id)
        } else {
            Input::Idle
        }
    }

    pub(super) fn navigate_top_page_ui(&mut self, page_id: PageId) -> Input {
        let prev = self.page;
        let input = self.client.navigate_top_page(page_id);
        if prev != self.page && self.page == SETTINGS {
            self.previous_page = prev;
        }
        if prev != self.page {
            self.rule_sim_focus = false;
            self.focus = Default::default();
        }
        input
    }

    /// Keys shared by every page; `None` lets the page handle the key.
    pub(super) fn page_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if key.code == KeyCode::Char('/') && !control && !alt {
            match self.page {
                PROXIES => {
                    if self.proxies.subview == crate::client::proxies::ProxiesSubview::Nodes {
                        return Some(self.node_search());
                    }
                    self.proxies.filtering = true;
                    return Some(Input::Idle);
                }
                CONNECTIONS => {
                    self.live_state.connection_filtering = true;
                    return Some(Input::Idle);
                }
                DNS => {
                    self.dns_state.filtering = true;
                    return Some(Input::Idle);
                }
                RULES => {
                    if self.rules.subview == crate::client::rules::RulesSubview::Toml {
                        return Some(self.rule_search());
                    }
                    self.rule_sim_focus = true;
                    return Some(Input::Idle);
                }
                PROFILES => {
                    self.profiles.filtering = true;
                    return Some(Input::Idle);
                }
                LOGS => {
                    if let Some(viewer) = self.viewer.as_mut() {
                        let cmd = viewer.key(key);
                        return Some(self.client.log_command(cmd));
                    }
                    return Some(Input::Idle);
                }
                _ => {}
            }
        }
        if control || alt {
            return None;
        }
        // Global numeric navigation `1`–`9` and `,` Settings.
        if let KeyCode::Char(c @ '1'..='9') = key.code {
            return Some(self.navigate_number_key(c as usize - '1' as usize));
        }
        if key.code == KeyCode::Char(',') {
            return Some(self.navigate_top_page_ui(PageId::Settings));
        }
        // Global runtime keys (DESIGN.md §2.2) outside pages that override them.
        if key.code == KeyCode::Char('m') && !matches!(self.page, LOGS | SETTINGS) {
            return Some(self.client.cycle_mode());
        }
        if key.code == KeyCode::Char('u')
            && self.client.transient_undo.is_some()
            && !matches!(self.page, PROXIES | LOGS)
        {
            return Some(self.client.trigger_transient_undo());
        }
        if key.code == KeyCode::Char('s')
            && !self.is_direct_core()
            && !matches!(self.page, LOGS | PROFILES)
        {
            return Some(self.toggle_active());
        }
        if key.code == KeyCode::Char('p') {
            match self.page {
                CONNECTIONS => return Some(self.toggle_live_pause()),
                DNS => {
                    self.client.toggle_dns_pause();
                    return Some(Input::Idle);
                }
                MONITOR => {
                    if let Some(m) = &mut self.overlays.monitor {
                        m.paused = !m.paused;
                    }
                    return Some(Input::Idle);
                }
                _ => {
                    self.palette = Some(Palette::with_prefix("@"));
                    return Some(Input::Idle);
                }
            }
        }
        if key.code == KeyCode::Char('[') || key.code == KeyCode::Char(']') {
            let forward = key.code == KeyCode::Char(']');
            match self.page {
                PROXIES => {
                    if !self.is_direct_core() {
                        self.client.toggle_proxies_subview();
                        if self.proxies.subview == crate::client::proxies::ProxiesSubview::Nodes {
                            return Some(self.ensure_node_editor());
                        }
                    }
                    return Some(Input::Idle);
                }
                DNS => {
                    self.dns_state.side_tab = if forward {
                        self.dns_state.side_tab.next()
                    } else {
                        self.dns_state.side_tab.prev()
                    };
                    return Some(Input::Idle);
                }
                RULES => {
                    if !self.is_direct_core() {
                        self.rules.subview = if forward {
                            self.rules.subview.next()
                        } else {
                            self.rules.subview.prev()
                        };
                    }
                    return Some(Input::Idle);
                }
                PROFILES => {
                    self.profiles.subview = if forward {
                        self.profiles.subview.next()
                    } else {
                        self.profiles.subview.prev()
                    };
                    if self.profiles.subview == crate::client::profiles::ProfilesSubview::Editor
                        && self.editor.is_none()
                    {
                        return Some(self.operation(Operation::Edit));
                    }
                    return Some(Input::Idle);
                }
                MONITOR => {
                    if let Some(m) = &mut self.overlays.monitor {
                        m.range = if forward {
                            m.range.next()
                        } else {
                            m.range.prev()
                        };
                    }
                    return Some(Input::Idle);
                }
                DIAGNOSTICS => {
                    self.doctor.subview = if forward {
                        self.doctor.subview.next()
                    } else {
                        self.doctor.subview.prev()
                    };
                    if self.doctor.subview == crate::client::doctor::DoctorSubview::NodeTest
                        && self.overlays.diagnostics.is_none()
                    {
                        return Some(self.active_operation(Operation::Diagnostics));
                    }
                    if self.doctor.subview == crate::client::doctor::DoctorSubview::NetTools
                        && self.overlays.diagnostics.is_none()
                    {
                        return Some(self.active_operation(Operation::NetTools));
                    }
                    return Some(Input::Idle);
                }
                _ => {}
            }
        }
        None
    }

    /// Global keys allowed while browsing the Logs page viewer.
    pub(super) fn viewer_page_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        if self.page != LOGS
            || !self.viewer.as_ref().is_some_and(logs::Viewer::browsing)
            || key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        match key.code {
            KeyCode::Char(c @ '1'..='9') => Some(self.navigate_number_key(c as usize - '1' as usize)),
            KeyCode::Char(',') => Some(self.navigate_top_page_ui(PageId::Settings)),
            KeyCode::Char(':') => {
                self.palette = Some(Palette::default());
                Some(Input::Idle)
            }
            KeyCode::Char('?') => {
                self.set_help_scroll(Some(0));
                Some(Input::Idle)
            }
            KeyCode::Char('q') => Some(self.run_command(commands::Id::Quit)),
            _ => None,
        }
    }

    pub(super) fn palette_key(&mut self, key: event::KeyEvent) -> Input {
        let count = self.palette_matches().len();
        let palette = self.palette.as_mut().unwrap();
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            palette.focus = match palette.focus {
                PaletteFocus::Search => PaletteFocus::List,
                PaletteFocus::List => PaletteFocus::Search,
            };
            return Input::Idle;
        }
        let page_size = usize::from(palette.viewport_height.get().max(1));
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        let list_mode = palette.focus == PaletteFocus::List;
        match key.code {
            KeyCode::Esc => self.palette = None,
            KeyCode::Char('k') if ctrl => self.palette = None,
            KeyCode::Down => {
                palette.selected = (palette.selected + 1).min(count.saturating_sub(1))
            }
            KeyCode::Char('n') if ctrl => {
                palette.selected = (palette.selected + 1).min(count.saturating_sub(1))
            }
            KeyCode::Char('j') if list_mode && key.modifiers.is_empty() => {
                palette.selected = (palette.selected + 1).min(count.saturating_sub(1))
            }
            KeyCode::Up => palette.selected = palette.selected.saturating_sub(1),
            KeyCode::Char('p') if ctrl => palette.selected = palette.selected.saturating_sub(1),
            KeyCode::Char('k') if list_mode && key.modifiers.is_empty() => {
                palette.selected = palette.selected.saturating_sub(1)
            }
            KeyCode::PageDown => {
                palette.selected = (palette.selected + page_size).min(count.saturating_sub(1))
            }
            KeyCode::Char('d') if ctrl => {
                palette.selected = (palette.selected + page_size).min(count.saturating_sub(1))
            }
            KeyCode::PageUp => palette.selected = palette.selected.saturating_sub(page_size),
            KeyCode::Char('u') if ctrl && list_mode => {
                palette.selected = palette.selected.saturating_sub(page_size)
            }
            KeyCode::Home if palette.focus == PaletteFocus::List => palette.selected = 0,
            KeyCode::End if palette.focus == PaletteFocus::List => {
                palette.selected = count.saturating_sub(1)
            }
            KeyCode::Char('G') if list_mode => palette.selected = count.saturating_sub(1),
            KeyCode::Left if palette.focus == PaletteFocus::Search => {
                palette.cursor = palette.cursor.saturating_sub(1)
            }
            KeyCode::Right if palette.focus == PaletteFocus::Search => {
                palette.cursor = (palette.cursor + 1).min(palette.query.chars().count())
            }
            KeyCode::Home => palette.cursor = 0,
            KeyCode::End => palette.cursor = palette.query.chars().count(),
            KeyCode::Backspace if palette.focus == PaletteFocus::Search && palette.cursor > 0 => {
                palette.cursor -= 1;
                palette.query.remove(palette.byte());
                palette.selected = 0;
            }
            KeyCode::Delete
                if palette.focus == PaletteFocus::Search
                    && palette.cursor < palette.query.chars().count() =>
            {
                palette.query.remove(palette.byte());
                palette.selected = 0;
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                palette.query.clear();
                palette.cursor = 0;
                palette.selected = 0;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                palette.insert(&c.to_string());
            }
            KeyCode::Enter => {
                let index = palette.selected;
                return self.palette_run(index);
            }
            _ => {}
        }
        Input::Idle
    }

    fn build_nav_items(&self) -> (Vec<NavItem>, Option<NavItem>) {
        let visible_main = self.visible_main_pages();
        let active_page = self.client.top_page();
        let live_conns = self.live().map(|s| s.active.max(s.connections.len()));
        let diag_fails = self.doctor.counts().2;
        let rules_dirty = self.rule_editor.as_ref().is_some_and(Editor::is_dirty)
            || self.routing_drafts.values().any(|d| d.editor.is_dirty());
        let nodes_dirty = self.node_editor.as_ref().is_some_and(Editor::is_dirty)
            || self.node_drafts.values().any(|d| d.editor.is_dirty());

        let main_items: Vec<NavItem> = visible_main
            .into_iter()
            .enumerate()
            .map(|(idx, id)| NavItem {
                id,
                key: (idx + 1).to_string(),
                full_label: t(id.title_key()).to_owned(),
                short_label: t(id.short_title_key()).to_owned(),
                active: id == active_page,
                dirty: !self.is_direct_core()
                    && ((id == PageId::Rules && rules_dirty)
                        || (id == PageId::Proxies && nodes_dirty)),
                badge_count: (id == PageId::Connections).then_some(live_conns).flatten(),
                fail_count: if id == PageId::Diagnostics {
                    diag_fails
                } else {
                    0
                },
                group: t(id.group_key()),
            })
            .collect();

        let settings_item = NavItem {
            id: PageId::Settings,
            key: ",".into(),
            full_label: t(PageId::Settings.title_key()).to_owned(),
            short_label: t(PageId::Settings.short_title_key()).to_owned(),
            active: active_page == PageId::Settings,
            dirty: false,
            badge_count: None,
            fail_count: 0,
            group: t(PageId::Settings.group_key()),
        };

        (main_items, Some(settings_item))
    }

    /// Render the responsive shell chrome (DESIGN.md §4 & §5.1) and return the inner content Rect.
    pub(super) fn render_frame(&self, f: &mut Frame<'_>) -> Rect {
        let area = f.area();
        let pal = tokens::active();
        let bp = Width::of(area.width);

        // Paint non-transparent canvas background across full viewport.
        if pal.has_canvas_bg() {
            let canvas_st = pal.canvas_style();
            let buf = f.buffer_mut();
            for y in area.y..area.bottom() {
                for x in area.x..area.right() {
                    if let Some(cell) = buf.cell_mut((x, y)) {
                        cell.set_style(canvas_st);
                    }
                }
            }
        }

        let use_sidebar = match self.preferences.nav_style {
            NavStyle::Sidebar => bp != Width::Narrow,
            NavStyle::Tabs => false,
            NavStyle::Auto => bp == Width::Wide,
        };
        let use_tabs = !use_sidebar && bp != Width::Narrow;

        // 1. Header row (row 0)
        let active = self.active_core();
        let live_snap = self.live();
        let (exit_node, exit_latency_ms) = if let Some(snap) = live_snap {
            let (chain, delay, _) = crate::client::live::exit_chain(snap);
            (chain.last().cloned(), delay)
        } else {
            (None, None)
        };
        let visible_all = self.client.visible_pages();
        let cur_page_id = self.client.top_page();
        let compact_page = if bp == Width::Narrow {
            let pos = visible_all
                .iter()
                .position(|&p| p == cur_page_id)
                .unwrap_or(0);
            Some((pos + 1, visible_all.len().max(1), t(cur_page_id.title_key())))
        } else {
            None
        };
        let direct_str = self
            .client
            .direct_core
            .as_ref()
            .map(|p| p.display().to_string());
        let header_model = HeaderModel {
            profile_name: active.map(|r| r.instance.name.as_str()),
            state: active.map(|r| r.state.as_str()),
            state_label: active
                .map(|r| state_label(&r.state))
                .unwrap_or_else(|| t("Stopped")),
            uptime_secs: active.filter(|r| r.pid.is_some()).map(|r| r.uptime),
            mode_label: live_snap.map(|s| mode_label(s.mode)),
            sys_proxy: live_snap.is_some_and(|s| s.system_proxy),
            tun: live_snap.is_some_and(|s| s.tun),
            allow_lan: live_snap.is_some_and(|s| s.allow_lan),
            live: live_snap.is_some(),
            up_rate: self.runtime.rates[0],
            down_rate: self.runtime.rates[1],
            active_conns: live_snap.map_or(0, |s| s.active.max(s.connections.len())),
            exit_node: exit_node.as_deref(),
            exit_latency_ms,
            paused: (self.page == CONNECTIONS && self.live_state.frozen.is_some())
                || (self.page == DNS && self.dns_state.frozen.is_some())
                || (self.page == MONITOR
                    && self.overlays.monitor.as_ref().is_some_and(|m| m.paused)),
            direct_socket: direct_str.as_deref(),
            compact_page,
        };
        render_header(f, Rect::new(area.x, area.y, area.width, 1), &header_model);

        let mut content_y = area.y + 1;
        let (main_items, settings_item) = self.build_nav_items();

        // 2. Optional TabBar row (80–119 or forced tabs)
        if use_tabs && content_y < area.bottom().saturating_sub(1) {
            let tab_area = Rect::new(area.x, content_y, area.width, 1);
            for (rect, id) in render_tab_bar(f, tab_area, &main_items, settings_item.as_ref()) {
                self.hit(rect, Target::TopPage(id));
            }
            content_y += 1;
        }

        // 3. Optional Sidebar (20 cols on left at >=120 or forced sidebar)
        let body_bottom = area.bottom().saturating_sub(1);
        let mut content_x = area.x;
        if use_sidebar && area.width >= 40 && body_bottom > content_y {
            let sb_w = 20u16;
            let sb_area = Rect::new(area.x, content_y, sb_w, body_bottom - content_y);
            let takeover_tag = match (
                live_snap.is_some_and(|s| s.tun),
                live_snap.is_some_and(|s| s.system_proxy),
            ) {
                (true, _) => "TUN",
                (false, true) => "SYS",
                _ => "",
            };
            let mini = active.map(|row| MiniProfileStatus {
                name: if self.is_direct_core() {
                    "DIRECT"
                } else {
                    row.instance.name.as_str()
                },
                state: &row.state,
                state_label: state_label(&row.state),
                uptime_secs: (row.pid.is_some()).then_some(row.uptime),
                mode_label: live_snap.map_or("—", |s| mode_label(s.mode)),
                takeover_tag,
            });
            for (rect, id) in
                render_sidebar(f, sb_area, &main_items, settings_item.as_ref(), mini.as_ref())
            {
                self.hit(rect, Target::TopPage(id));
            }
            content_x = area.x + sb_w + u16::from(pal.density.is_comfortable());
        }

        let content_w = area.right().saturating_sub(content_x);

        // 4. Optional 1-row Banner under header (manager offline / runtime error)
        let banner_msg: Option<(Tone, String)> = if !self.runtime.manager_error.is_empty() {
            Some((
                Tone::Warning,
                format!("{} — {}", t("Manager disconnected"), self.runtime.manager_error),
            ))
        } else if !self.runtime.error.is_empty() && active.is_some_and(|r| r.pid.is_some()) {
            Some((
                Tone::Warning,
                format!("{} — {}", t("Reconnecting"), self.runtime.error),
            ))
        } else {
            None
        };
        if let Some((tone, msg)) = banner_msg {
            if content_y < body_bottom && content_w > 4 {
                render_banner(
                    f,
                    Rect::new(content_x, content_y, content_w, 1),
                    tone,
                    &msg,
                    Some(&format!("r {}", t("Retry"))),
                );
                content_y += 1;
            }
        }

        // 5. Bottom 1-row StatusBar
        if area.height >= 2 {
            let status_area = Rect::new(area.x, area.bottom() - 1, area.width, 1);
            let running_tasks = self
                .client
                .tasks
                .records
                .iter()
                .filter(|r| r.finished.is_none())
                .count();
            let spinner = self.spinner();
            let focus = self.focus_label();
            let hints = self.page_hints();
            let more = t("? more");

            let filter_query = self.active_inline_filter();
            let impact = self.rules_impact_info(status_area.width);
            let left = if let Some(q) = filter_query {
                StatusLeft::Filter { query: q }
            } else if let Some((tone, msg, undo)) = self.active_toast_info() {
                StatusLeft::Toast {
                    tone,
                    message: msg,
                    undo,
                }
            } else if let Some((tone, ref msg, keys)) = impact {
                StatusLeft::Impact {
                    tone,
                    message: msg,
                    keys,
                }
            } else {
                StatusLeft::Hints {
                    focus: &focus,
                    hints: &hints,
                    more,
                }
            };
            if let Some(task_rect) =
                render_status_bar(f, status_area, left, running_tasks, spinner)
            {
                self.hit(task_rect, Target::TaskDetails);
            }
        }

        Rect::new(
            content_x,
            content_y,
            content_w,
            body_bottom.saturating_sub(content_y),
        )
    }

    fn active_inline_filter(&self) -> Option<&str> {
        if self.page == PROXIES && self.proxies.filtering {
            Some(&self.proxies.filter)
        } else if self.page == CONNECTIONS && self.live_state.connection_filtering {
            Some(&self.live_state.connection_filter)
        } else if self.page == DNS && self.dns_state.filtering {
            Some(&self.dns_state.filter)
        } else if self.page == PROFILES && self.profiles.filtering {
            Some(&self.profiles.filter)
        } else {
            None
        }
    }

    fn active_toast_info(&self) -> Option<(Tone, &str, bool)> {
        use crate::client::undo::ToastKind;
        let toast = self.client.toast.as_ref()?;
        if toast.expires_at.is_some_and(|at| Instant::now() >= at) {
            return None;
        }
        let tone = match toast.kind {
            ToastKind::Info => Tone::Info,
            ToastKind::Success | ToastKind::TransientUndo | ToastKind::PersistentRollback => {
                Tone::Success
            }
            ToastKind::Warning => Tone::Warning,
            ToastKind::Error => Tone::Danger,
        };
        let undo = toast.kind == ToastKind::TransientUndo && self.client.transient_undo.is_some();
        Some((tone, &toast.message, undo))
    }

    fn rules_impact_info(&self, width: u16) -> Option<(Role, String, &'static str)> {
        use astra_ipc::management::v2::EffectKind;
        if self.page != RULES || self.is_direct_core() {
            return None;
        }
        let dirty = self.rule_editor.as_ref().is_some_and(Editor::is_dirty);
        let narrow = width < 100;
        if let Some(outcome) = &self.rules.dry_run.outcome {
            let g = tokens::glyphs();
            let (role, msg) = match outcome.effect {
                EffectKind::Applied => (
                    Role::Success,
                    format!(
                        "{} {} · {}",
                        g.running,
                        t("Unsaved"),
                        if narrow {
                            t("hot-reload · 0 dropped")
                        } else {
                            t("will hot-reload · no restart · 0 connections dropped")
                        }
                    ),
                ),
                EffectKind::NextStart => (
                    Role::Warning,
                    format!(
                        "{} {} · {}",
                        g.running,
                        t("Unsaved"),
                        if narrow {
                            t("needs core restart")
                        } else {
                            t("requires core restart to apply")
                        }
                    ),
                ),
                EffectKind::Rejected => (
                    Role::Danger,
                    format!("{} {}: {}", g.fail, t("Validation failed"), outcome.message),
                ),
            };
            return Some((role, msg, "Ctrl-S save · Ctrl-Z revert"));
        }
        if dirty {
            return Some((
                Role::Warning,
                format!("{} {}", tokens::glyphs().running, t("Unsaved routing draft")),
                "Ctrl-S save · Ctrl-Z revert",
            ));
        }
        None
    }

    fn page_hints(&self) -> String {
        if self.palette.is_some() {
            return t("↑↓ select · Enter run · Tab focus · Esc close").to_owned();
        }
        if self.editor.is_some() {
            return t("Enter edit · Space toggle · Ctrl-S save · Ctrl-Z undo · Esc back").to_owned();
        }
        let raw = match self.page {
            OVERVIEW if self.is_direct_core() => "Tab pane · Enter open · m mode · Space toggle",
            OVERVIEW => "Tab pane · Enter open · m mode · s start/stop · Space toggle",
            PROXIES if self.is_direct_core() => {
                "Tab pane · Enter select · t test · T test all · f fastest · o sort · c chain"
            }
            PROXIES => "Tab pane · Enter select · t test · T test all · f fastest · o sort · c chain · [ ] segment",
            CONNECTIONS if self.is_direct_core() => {
                "Enter detail · x close · X close all · p pause · / filter · r explain"
            }
            CONNECTIONS => "Enter detail · x close · X close all · p pause · / filter · r explain · a quick rule",
            DNS => "Enter detail · q lookup · i Fake-IP · p pause · / filter · [ ] tab",
            RULES if self.is_direct_core() => "Enter edit query · Enter run",
            RULES => "Space toggle · a add · e edit · Alt-↑↓ move · Ctrl-S save · [ ] segment",
            PROFILES => "Enter activate · s start/stop · R restart · l reload · n new · i import · [ ] segment",
            LOGS => "f follow · / search · ←→ level · w wrap · y copy · s source",
            MONITOR => "[ ] range · p pause",
            DIAGNOSTICS => "Enter run · F fix · x ignore · r recheck · [ ] segment",
            SETTINGS => "Tab pane · Enter change · ←→ value · Alt-↑↓ reorder",
            _ => "Tab pane · : commands · ? help",
        };
        t(raw).to_owned()
    }

    /// Render the prefix-aware grouped Command Palette overlay (DESIGN.md §2.2 & §4).
    pub(super) fn render_palette(&self, f: &mut Frame<'_>) {
        let Some(palette) = &self.palette else {
            return;
        };
        let entries = self.palette_matches();
        let area = f.area();

        enum RowKind<'a> {
            Header(&'static str),
            Item(usize, &'a Entry),
        }
        let mut display_rows: Vec<RowKind<'_>> = Vec::new();
        let mut last_scope: Option<&'static str> = None;
        for (i, entry) in entries.iter().enumerate() {
            if last_scope != Some(entry.scope) {
                display_rows.push(RowKind::Header(entry.scope));
                last_scope = Some(entry.scope);
            }
            display_rows.push(RowKind::Item(i, entry));
        }

        let popup = palette_rect(area, display_rows.len().max(1));
        let pal = tokens::active();
        let raised = pal.raised_style();
        let g = pal.glyphs();

        let footer = Line::from(crate::theme::key_hints(&format!(
            "> {} · @ {} · # {} · ? {}",
            t("actions"),
            t("profiles"),
            t("nodes"),
            t("help")
        )));
        let inner = render_overlay_box(
            f,
            popup,
            &format!("{} · {}", t("Commands"), entries.len()),
            Role::Accent,
            Some(footer),
        );
        if inner.width < 10 || inner.height < 2 {
            return;
        }

        let input_area = Rect::new(inner.x + 1, inner.y, inner.width.saturating_sub(2), 1);
        let list_area = Rect::new(
            inner.x,
            inner.y + 1,
            inner.width,
            inner.height.saturating_sub(1),
        );
        palette.viewport_height.set(list_area.height.max(1));

        // Search input row
        let cursor = palette.byte();
        let mut q_spans = vec![Span::styled(
            format!("{} ", g.chevron_r),
            raised.patch(pal.fg(Role::Accent)).add_modifier(Modifier::BOLD),
        )];
        if palette.query.is_empty() {
            q_spans.push(Span::styled("▏", raised.patch(pal.fg(Role::Accent))));
            q_spans.push(Span::styled(
                t("Type a command or search…"),
                raised.patch(pal.fg(Role::TextFaint)),
            ));
        } else {
            q_spans.push(Span::styled(
                palette.query[..cursor].to_owned(),
                raised.add_modifier(Modifier::BOLD),
            ));
            if palette.focus == PaletteFocus::Search {
                q_spans.push(Span::styled("▏", raised.patch(pal.fg(Role::Accent))));
            }
            q_spans.push(Span::styled(
                palette.query[cursor..].to_owned(),
                raised.add_modifier(Modifier::BOLD),
            ));
        }
        f.render_widget(Paragraph::new(Line::from(q_spans)), input_area);

        if entries.is_empty() {
            f.render_widget(
                Paragraph::new(Span::styled(
                    format!("  {}", t("No results")),
                    raised.patch(pal.fg(Role::TextFaint)),
                )),
                Rect::new(list_area.x, list_area.y, list_area.width, 1),
            );
            return;
        }

        let selected_idx = palette.selected.min(entries.len().saturating_sub(1));
        let sel_display_row = display_rows
            .iter()
            .position(|r| matches!(r, RowKind::Item(i, _) if *i == selected_idx))
            .unwrap_or(0);
        let body_h = list_area.height as usize;
        let start = sel_display_row
            .saturating_sub(body_h / 2)
            .min(display_rows.len().saturating_sub(body_h));

        let sel_st = pal
            .style(Role::OnAccent, Role::AccentBg)
            .add_modifier(Modifier::BOLD);
        self.hits.borrow_mut().clear();

        for (offset, row) in display_rows.iter().skip(start).take(body_h).enumerate() {
            let y = list_area.y + offset as u16;
            let row_rect = Rect::new(list_area.x, y, list_area.width, 1);
            match row {
                RowKind::Header(scope) => {
                    f.render_widget(
                        Paragraph::new(Span::styled(
                            format!(" {}", t(scope)),
                            raised
                                .patch(pal.fg(Role::TextFaint))
                                .add_modifier(Modifier::BOLD),
                        )),
                        row_rect,
                    );
                }
                RowKind::Item(idx, entry) => {
                    let is_sel = *idx == selected_idx;
                    let base_st = if is_sel {
                        sel_st
                    } else if entry.unavailable.is_some() {
                        raised.patch(pal.fg(Role::TextFaint))
                    } else {
                        raised
                    };
                    if is_sel {
                        f.render_widget(
                            Paragraph::new(" ".repeat(row_rect.width as usize)).style(sel_st),
                            row_rect,
                        );
                    }
                    let key_w = text::width(entry.key) as u16;
                    let label_budget = row_rect.width.saturating_sub(key_w + 5) as usize;
                    let full_label = if let Some(reason) = entry.unavailable {
                        format!("{}  {} {}", entry.label, g.dash, t(reason))
                    } else {
                        entry.label.clone()
                    };
                    let fitted = text::truncate_cells(&full_label, label_budget, g.ellipsis);
                    let (_, raw_q) = crate::client::palette::parse_prefix(&palette.query);
                    let mut spans = vec![Span::styled(
                        if is_sel {
                            format!(" {} ", g.chevron_r)
                        } else {
                            "   ".to_owned()
                        },
                        base_st,
                    )];
                    if !raw_q.is_empty() && !is_sel {
                        spans.extend(highlight_query(&fitted, raw_q, base_st));
                    } else {
                        spans.push(Span::styled(fitted, base_st));
                    }
                    f.render_widget(
                        Paragraph::new(Line::from(spans)),
                        Rect::new(row_rect.x, y, row_rect.width.saturating_sub(key_w + 2), 1),
                    );
                    if key_w > 0 && key_w + 2 < row_rect.width {
                        let kst = if is_sel {
                            sel_st
                        } else {
                            raised
                                .patch(pal.fg(Role::Accent))
                                .add_modifier(Modifier::BOLD)
                        };
                        f.render_widget(
                            Paragraph::new(Span::styled(entry.key, kst)),
                            Rect::new(row_rect.right().saturating_sub(key_w + 1), y, key_w, 1),
                        );
                    }
                    self.hit(row_rect, Target::Palette(*idx));
                }
            }
        }
    }

    /// Unified mouse click & scroll handler using `Ui::hits` (DESIGN.md §0.4).
    pub(super) fn mouse(&mut self, mouse: MouseEvent) -> Input {
        let (x, y) = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                return self.key(event::KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
            }
            MouseEventKind::ScrollDown => {
                return self.key(event::KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            }
            MouseEventKind::Down(MouseButton::Left) => {}
            _ => return Input::Idle,
        }
        let target = self.hits.borrow().hit(x, y).cloned();
        let Some(target) = target else {
            return Input::Idle;
        };
        match target {
            Target::TopPage(id) => self.navigate_top_page_ui(id),
            Target::Segment(idx) => self.select_page_segment(idx),
            Target::OverviewGroup(idx) => {
                self.live_state.group_selection = idx;
                self.proxies.subview = crate::client::proxies::ProxiesSubview::Groups;
                self.navigate_top_page_ui(PageId::Proxies)
            }
            Target::OverviewMode(mode) => self.client.set_mode_with_undo(mode),
            Target::OverviewToggle(which) => match which {
                0 => self.client.toggle_inbound_system_proxy(),
                1 => self.client.toggle_inbound_tun(),
                _ => self.client.toggle_inbound_allow_lan(),
            },
            Target::ProxyGroup(idx) => {
                self.live_state.group_selection = idx;
                self.proxies.member_selection = 0;
                self.client.pane_focus = crate::client::navigation::PaneFocus::Left;
                Input::Idle
            }
            Target::ProxyMember(idx) => {
                self.proxies.member_selection = idx;
                self.client.pane_focus = crate::client::navigation::PaneFocus::Right;
                self.select_current_proxy_member()
            }
            Target::ProxySource(idx) => {
                self.proxies.source_selection = idx;
                Input::Idle
            }
            Target::ConnectionRow(idx) => {
                self.select_connection(idx);
                self.client.pane_focus = crate::client::navigation::PaneFocus::Left;
                Input::Idle
            }
            Target::ConnNetChip(filter) => {
                self.live_state.conn_net_filter = filter;
                self.live_state.connection_selection = 0;
                Input::Idle
            }
            Target::CloseAllConns => self.close_all_connections(),
            Target::DnsRow(idx) => {
                self.client.select_dns(idx);
                Input::Idle
            }
            Target::RuleRow(idx) => {
                self.rules.selected_rule_index = Some(idx);
                Input::Idle
            }
            Target::ProfileRow(idx) => self.client.select_profile_index(idx),
            Target::HealthRow(idx) => {
                self.doctor.selected = idx;
                Input::Idle
            }
            Target::NetToolPick(idx) => {
                self.nettool_index = idx;
                Input::Idle
            }
            Target::SettingsCategory(idx) => {
                self.settings_category = idx.min(crate::client::settings::SETTINGS_CATEGORIES.len() - 1);
                self.settings_cursor = 0;
                self.client.pane_focus = crate::client::navigation::PaneFocus::Left;
                Input::Idle
            }
            Target::SettingsRow(idx) => {
                self.settings_cursor = idx;
                self.client.pane_focus = crate::client::navigation::PaneFocus::Right;
                self.activate_current_setting(1)
            }
            Target::Palette(idx) => self.palette_run(idx),
            Target::DialogCancel => {
                self.prompt = None;
                self.prompt_error = None;
                Input::Idle
            }
            Target::DialogConfirm => self.submit_prompt("yes".into()),
            Target::TaskDetails => self.run_command(commands::Id::Tasks),
            Target::Back => {
                self.client.tasks.details = None;
                Input::Idle
            }
        }
    }

    fn select_page_segment(&mut self, idx: usize) -> Input {
        match self.page {
            PROXIES => {
                if !self.is_direct_core() {
                    self.proxies.subview =
                        crate::client::proxies::ProxiesSubview::from_index(idx);
                    if self.proxies.subview == crate::client::proxies::ProxiesSubview::Nodes {
                        return self.ensure_node_editor();
                    }
                }
            }
            DNS => {
                self.dns_state.side_tab = crate::client::dns::DnsSideTab::from_index(idx);
            }
            RULES => {
                if !self.is_direct_core() {
                    self.rules.subview = crate::client::rules::RulesSubview::from_index(idx);
                }
            }
            PROFILES => {
                self.profiles.subview = crate::client::profiles::ProfilesSubview::from_index(idx);
                if self.profiles.subview == crate::client::profiles::ProfilesSubview::Editor
                    && self.editor.is_none()
                {
                    return self.operation(Operation::Edit);
                }
            }
            DIAGNOSTICS => {
                self.doctor.subview = crate::client::doctor::DoctorSubview::from_index(idx);
                if self.doctor.subview == crate::client::doctor::DoctorSubview::NodeTest
                    && self.overlays.diagnostics.is_none()
                {
                    return self.active_operation(Operation::Diagnostics);
                }
                if self.doctor.subview == crate::client::doctor::DoctorSubview::NetTools
                    && self.overlays.diagnostics.is_none()
                {
                    return self.active_operation(Operation::NetTools);
                }
            }
            _ => {}
        }
        Input::Idle
    }
}

/// Highlights every whitespace-separated query token in `text` while keeping total display width intact.
fn highlight_query(text_in: &str, query: &str, base: Style) -> Vec<Span<'static>> {
    let tokens_q: Vec<&str> = query.split_whitespace().collect();
    if tokens_q.is_empty() {
        return vec![Span::styled(text_in.to_owned(), base)];
    }
    let mut spans = vec![Span::styled(text_in.to_owned(), base)];
    for token in tokens_q {
        let mut next = Vec::with_capacity(spans.len());
        for span in spans {
            if span.style == base {
                next.extend(crate::theme::mark_matches(&span.content, token, base));
            } else {
                next.push(span);
            }
        }
        spans = next;
    }
    spans
}
