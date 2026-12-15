use crate::client::activity::ActivitySubview;
use crate::client::layout::PageId;
use crate::client::protocol::Action;
use crate::client::windows::{Launch, View};
use crate::client::{navigation as shell, state::*, tr};

/// Primary 6 views + `,` Settings.
pub const HOME: usize = 0;
pub const OVERVIEW: usize = HOME;
pub const PROXIES: usize = 1;
pub const ACTIVITY: usize = 2;
pub const RULES: usize = 3;
pub const DOCTOR: usize = 4;
pub const PROFILES: usize = 5;
pub const SETTINGS: usize = 6;

/// Subview/compatibility constants mapped onto the 6-view hierarchy.
pub const CONNECTIONS: usize = ACTIVITY;
pub const DNS: usize = ACTIVITY;
pub const LOGS: usize = ACTIVITY;
pub const NODES: usize = PROXIES;

pub const PAGES: [(usize, &str); 7] = [
    (HOME, "1:概览"),
    (PROXIES, "2:节点"),
    (ACTIVITY, "3:活动"),
    (RULES, "4:规则"),
    (DOCTOR, "5:诊断"),
    (PROFILES, "6:配置档"),
    (SETTINGS, ",:设置"),
];

pub const PAGE_NAMES: [&str; 7] = [
    "Home", "Proxies", "Activity", "Rules", "Doctor", "Profiles", "Settings",
];

pub const PAGE_SHORT_NAMES: [&str; 7] = [
    "1:概览", "2:节点", "3:活动", "4:规则", "5:诊断", "6:配置档", ",:设置",
];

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponsiveLayout {
    /// `>= 110` cols: 34% left / 66% right.
    Wide { left_percent: u16, right_percent: u16 },
    /// `85..=109` cols: 40% left / 60% right (compact metrics).
    Compact { left_percent: u16, right_percent: u16 },
    /// `< 85` cols: single pane toggled with `Tab`.
    SinglePane,
}

pub fn responsive_layout(columns: u16) -> ResponsiveLayout {
    if columns >= 110 {
        ResponsiveLayout::Wide {
            left_percent: 34,
            right_percent: 66,
        }
    } else if columns >= 85 {
        ResponsiveLayout::Compact {
            left_percent: 40,
            right_percent: 60,
        }
    } else {
        ResponsiveLayout::SinglePane
    }
}

impl Client {
    pub fn toggle_pane_focus(&mut self) {
        self.pane_focus = self.pane_focus.toggle();
    }

    pub fn navigate(&mut self, page: usize) -> Input {
        self.suspend_editor();
        let page = page.min(SETTINGS);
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
        if self.page == ACTIVITY && page != ACTIVITY {
            self.close_viewer();
        }
        self.page = page;
        if page == shell::SETTINGS {
            self.program_info.refresh = true;
        }
        if page == ACTIVITY {
            self.reveal_selected_connection();
        }
        self.live_state.connection_filtering = false;
        self.dns_state.filtering = false;
        self.dns_state.query_open = false;
        self.dns_state.status_open = false;
        self.dns_state.detail = false;
        self.runtime_picker = None;
        if page == ACTIVITY
            && self.activity.subview == ActivitySubview::Logs
            && self.viewer.is_none()
        {
            if let Some(name) = self.log_source() {
                return self.open_logs(name);
            }
        }
        if page == PROXIES {
            return self.ensure_node_editor();
        }
        if page == RULES {
            return self.ensure_rule_editor();
        }
        if page == DOCTOR && self.doctor.report.is_none() && !self.doctor.loading {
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
        self.preferences.layout.visible_pages()
    }

    pub fn top_page(&self) -> PageId {
        PageId::from_sub_page(self.page)
    }

    pub fn navigate_top_page(&mut self, id: PageId) -> Input {
        if id == PageId::Activity {
            let visible = self.preferences.layout.visible_activity_subviews();
            if !visible.iter().any(|&(_, sub)| sub == self.activity.subview) {
                if let Some(&(_, first)) = visible.first() {
                    self.activity.subview = first;
                }
            }
        }
        self.navigate(id.default_sub_page())
    }

    pub fn cycle_visible_activity_subview(&mut self, delta: isize) -> Input {
        let visible = self.preferences.layout.visible_activity_subviews();
        if visible.is_empty() {
            return Input::Idle;
        }
        let cur_idx = visible
            .iter()
            .position(|&(_, sub)| sub == self.activity.subview)
            .unwrap_or(0);
        let len = visible.len() as isize;
        let next_idx = ((cur_idx as isize + delta).rem_euclid(len)) as usize;
        let next = visible[next_idx].1;
        if next != self.activity.subview {
            if self.activity.subview == ActivitySubview::Logs {
                self.close_viewer();
            }
            self.activity.subview = next;
            if next == ActivitySubview::Logs && self.viewer.is_none() {
                if let Some(name) = self.log_source() {
                    return self.open_logs(name);
                }
            }
        }
        Input::Idle
    }
}

impl Client {
    pub fn apply_launch(&mut self, launch: &Launch) -> Option<Action> {
        if let Some(view) = launch.view {
            if let Some(page) = view.page() {
                self.page = page;
            }
            match view {
                View::Connections => self.activity.subview = ActivitySubview::Connections,
                View::Dns => self.activity.subview = ActivitySubview::Dns,
                View::Logs => self.activity.subview = ActivitySubview::Logs,
                View::Nodes => {
                    self.proxies.subview = crate::client::proxies::ProxiesSubview::Sources
                }
                View::Diagnostics => {
                    self.doctor.subview = crate::client::doctor::DoctorSubview::ABComparison
                }
                View::Doctor => {
                    self.doctor.subview = crate::client::doctor::DoctorSubview::Health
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
        match launch.view {
            Some(View::TuiLog) => Some(Action::Logs("@tui".into())),
            Some(View::Logs) => self
                .selected()
                .map(|r| Action::Logs(r.instance.name.clone())),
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

#[cfg(test)]
#[path = "test/navigation_test.rs"]
mod tests;
