use crate::client::windows::{Launch, View};
use crate::client::{navigation as shell, state::*};
use crate::client::{
    protocol::{Action, Kind},
    tr,
};
pub const OVERVIEW: usize = 0;
pub const PROXIES: usize = 1;
pub const CONNECTIONS: usize = 2;
pub const DNS: usize = 3;
pub const RULES: usize = 4;
pub const LOGS: usize = 5;
pub const PROFILES: usize = 6;
pub const SETTINGS: usize = 7;

pub const PAGES: [(usize, &str); 8] = [
    (OVERVIEW, "Overview"),
    (PROXIES, "Proxies"),
    (CONNECTIONS, "Connections"),
    (DNS, "DNS queries"),
    (RULES, "Rules"),
    (LOGS, "Logs"),
    (PROFILES, "Profiles"),
    (SETTINGS, "Settings"),
];

pub const PAGE_NAMES: [&str; 8] = [
    PAGES[0].1, PAGES[1].1, PAGES[2].1, PAGES[3].1, PAGES[4].1, PAGES[5].1, PAGES[6].1, PAGES[7].1,
];

pub const PAGE_SHORT_NAMES: [&str; 8] = [
    "Overview", "Proxies", "Conns", "DNS", "Rules", "Logs", "Profiles", "Settings",
];

impl Client {
    pub fn navigate(&mut self, page: usize) -> Input {
        self.suspend_editor();
        let page = page.min(SETTINGS);
        if self.page != page {
            self.overlays.search_on_open = false;
        }
        if self.page == RULES && page != RULES {
            self.remember_routing_draft();
            self.rule_editor = None;
        }
        if self.page == LOGS && page != LOGS {
            self.close_viewer();
        }
        self.page = page;
        if page == shell::SETTINGS {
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
        if page == LOGS && self.viewer.is_none() {
            if let Some(name) = self.log_source() {
                return self.open_logs(name);
            }
        }
        if page == RULES {
            return self.ensure_rule_editor();
        }
        Input::Idle
    }
}

impl Client {
    pub fn apply_launch(&mut self, launch: &Launch) -> Option<Action> {
        if let Some(kind) = launch.kind {
            self.kind = kind;
        }
        if let Some(view) = launch.view {
            if let Some(page) = view.page() {
                self.page = page;
            }
        }
        if let Some(name) = &launch.instance {
            let Some(row_kind) = self
                .rows
                .iter()
                .find(|row| &row.instance.name == name)
                .map(|row| row.instance.kind)
            else {
                self.message = tr!("Instance unavailable: {}", name);
                return None;
            };
            self.kind = row_kind;
            if let Some(index) = self.rows().iter().position(|r| &r.instance.name == name) {
                self.selected_profile = index;
            }
            if row_kind == Kind::Core && launch.view == Some(View::Rules) {
                self.active_profile = Some(name.clone());
            }
        }
        match launch.view {
            Some(View::TuiLog) => Some(Action::Logs("@tui".into())),
            Some(View::Logs) => self
                .selected()
                .map(|r| Action::Logs(r.instance.name.clone())),
            Some(View::Diagnostics) => self
                .selected()
                .filter(|r| r.instance.kind == Kind::Core)
                .map(|r| Action::Diagnostics(r.instance.name.clone())),
            Some(View::Rules) => match self.ensure_rule_editor() {
                Input::Run(action, _) => Some(action),
                _ => None,
            },
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "test/navigation_test.rs"]
mod tests;
