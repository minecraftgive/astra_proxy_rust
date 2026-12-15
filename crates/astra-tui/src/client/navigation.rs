use crate::client::layout::PageId;
use crate::client::protocol::Action;
use crate::client::windows::{Launch, View};
use crate::client::{state::*, tr};

/// Unified 10-page IA indices (DESIGN.md §1.1).
pub const OVERVIEW: usize = 0;
pub const PROXIES: usize = 1;
pub const CONNECTIONS: usize = 2;
pub const DNS: usize = 3;
pub const RULES: usize = 4;
pub const PROFILES: usize = 5;
pub const LOGS: usize = 6;
pub const MONITOR: usize = 7;
pub const DIAGNOSTICS: usize = 8;
pub const SETTINGS: usize = 9;

/// Compatibility aliases for existing call sites / tests during migration.
pub const HOME: usize = OVERVIEW;
pub const NODES: usize = PROXIES;
pub const DOCTOR: usize = DIAGNOSTICS;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PaneFocus {
    #[default]
    Left,
    Right,
}

impl PaneFocus {
    pub fn toggle(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

impl Client {
    pub fn toggle_pane_focus(&mut self) {
        self.pane_focus = self.pane_focus.toggle();
    }

    pub fn navigate(&mut self, page: usize) -> Input {
        self.suspend_editor();
        let page = page.min(SETTINGS);
        let page_id = PageId::from_sub_page(page);
        if self.is_direct_core() && !page_id.allowed_in_direct_core() {
            self.message = crate::client::i18n::t("Requires the manager").to_owned();
            return Input::Idle;
        }
        if self.page != page {
            self.overlays.search_on_open = false;
            self.pane_focus = PaneFocus::Left;
        }
        if self.page == PROXIES && page != PROXIES {
            self.remember_node_draft();
            self.node_editor = None;
        }
        if self.page == RULES && page != RULES {
            self.remember_routing_draft();
            self.rule_editor = None;
        }
        if self.page == LOGS && page != LOGS {
            self.close_viewer();
        }
        self.page = page;
        if page == SETTINGS {
            self.program_info.refresh = true;
        }
        if page == CONNECTIONS {
            self.reveal_selected_connection();
        }
        self.live_state.connection_filtering = false;
        self.dns_state.filtering = false;
        self.dns_state.query_open = false;
        self.dns_state.status_open = false;
        self.dns_state.detail = false;
        self.runtime_picker = None;

        if self.is_direct_core() {
            if page == PROXIES {
                self.proxies.subview = crate::client::proxies::ProxiesSubview::Groups;
            } else if page == RULES {
                self.rules.subview = crate::client::rules::RulesSubview::RouteTest;
            } else if page == MONITOR && self.overlays.monitor.is_none() {
                self.open_monitor();
            }
            return Input::Idle;
        }

        if page == LOGS && self.viewer.is_none() {
            if let Some(name) = self.effective_log_source() {
                return self.open_logs(name);
            }
        }
        if page == PROXIES
            && self.proxies.subview == crate::client::proxies::ProxiesSubview::Nodes
        {
            return self.ensure_node_editor();
        }
        if page == RULES {
            return self.ensure_rule_editor();
        }
        if page == MONITOR && self.overlays.monitor.is_none() {
            self.open_monitor();
        }
        if page == DIAGNOSTICS && self.doctor.report.is_none() && !self.doctor.loading {
            if let Some(name) = self.active_core().map(|r| r.instance.name.clone()) {
                self.doctor.loading = true;
                return Input::Run(Action::Health(name), None);
            }
        }
        if page == PROFILES {
            if let Some(name) = self.selected().map(|r| r.instance.name.clone()) {
                if self.profiles.inspected_name.as_deref() != Some(name.as_str()) {
                    self.profiles.inspect_loading = true;
                    return Input::Run(Action::InspectProfile(name), None);
                }
            }
        }
        Input::Idle
    }

    pub fn visible_pages(&self) -> Vec<PageId> {
        self.preferences
            .layout
            .visible_pages()
            .into_iter()
            .filter(|p| !self.is_direct_core() || p.allowed_in_direct_core())
            .collect()
    }

    pub fn top_page(&self) -> PageId {
        PageId::from_sub_page(self.page)
    }

    pub fn navigate_top_page(&mut self, id: PageId) -> Input {
        self.navigate(id.default_sub_page())
    }
}

impl Client {
    pub fn apply_launch(&mut self, launch: &Launch) -> Option<Action> {
        if let Some(socket) = &launch.core_socket {
            self.direct_core = Some(socket.clone());
        }
        if let Some(view) = launch.view {
            if let Some(page) = view.page() {
                let id = PageId::from_sub_page(page);
                if !self.is_direct_core() || id.allowed_in_direct_core() {
                    self.page = page;
                }
            }
            match view {
                View::Nodes => {
                    self.proxies.subview = crate::client::proxies::ProxiesSubview::Nodes;
                }
                View::Diagnostics => {
                    self.doctor.subview = crate::client::doctor::DoctorSubview::NodeTest;
                }
                View::Doctor => {
                    self.doctor.subview = crate::client::doctor::DoctorSubview::Health;
                }
                View::TuiLog => {
                    self.page = LOGS;
                    self.log_source_override = Some("@tui".into());
                }
                View::Monitor => {
                    self.open_monitor();
                }
                _ => {}
            }
        }
        if let Some(name) = &launch.instance {
            let Some(index) = self.rows.iter().position(|row| &row.instance.name == name) else {
                self.message = tr!("Instance unavailable: {}", name);
                return None;
            };
            self.selected_profile = index;
            self.active_profile = Some(name.clone());
        }
        if self.is_direct_core() {
            return None;
        }
        match launch.view {
            Some(View::TuiLog) => Some(Action::Logs("@tui".into())),
            Some(View::Logs) => self
                .effective_log_source()
                .map(Action::Logs),
            Some(View::Diagnostics) => self
                .selected()
                .map(|r| Action::Diagnostics(r.instance.name.clone())),
            Some(View::Doctor) => self
                .selected()
                .map(|r| Action::Health(r.instance.name.clone())),
            Some(View::Nodes) => match self.ensure_node_editor() {
                Input::Run(action, _) => Some(action),
                _ => None,
            },
            Some(View::Rules) => match self.ensure_rule_editor() {
                Input::Run(action, _) => Some(action),
                _ => None,
            },
            _ => None,
        }
    }
}
