use serde::{Deserialize, Serialize};

use crate::client::activity::ActivitySubview;
use crate::client::navigation::{
    ACTIVITY, DOCTOR, HOME, PROFILES, PROXIES, RULES, SETTINGS,
};

pub const UI_LAYOUT_VERSION: u32 = 1;

/// Stage 3 pure-client top-level navigation page identifiers.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageId {
    #[serde(alias = "overview")]
    Home,
    Proxies,
    #[serde(alias = "traffic")]
    Activity,
    Rules,
    Doctor,
    #[serde(alias = "config")]
    Profiles,
    Settings,
}

impl PageId {
    pub const ALL: [Self; 7] = [
        Self::Home,
        Self::Proxies,
        Self::Activity,
        Self::Rules,
        Self::Doctor,
        Self::Profiles,
        Self::Settings,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Proxies => "proxies",
            Self::Activity => "activity",
            Self::Rules => "rules",
            Self::Doctor => "doctor",
            Self::Profiles => "profiles",
            Self::Settings => "settings",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim() {
            "home" | "overview" => Some(Self::Home),
            "proxies" => Some(Self::Proxies),
            "activity" | "traffic" => Some(Self::Activity),
            "rules" => Some(Self::Rules),
            "doctor" => Some(Self::Doctor),
            "profiles" | "config" => Some(Self::Profiles),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }

    /// Translation key for full page title.
    pub const fn title_key(self) -> &'static str {
        match self {
            Self::Home => "Overview",
            Self::Proxies => "Proxies",
            Self::Activity => "Activity",
            Self::Rules => "Rules",
            Self::Doctor => "Doctor",
            Self::Profiles => "Profiles",
            Self::Settings => "Settings",
        }
    }

    /// Translation key for compact page title.
    pub const fn short_title_key(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Proxies => "Proxies",
            Self::Activity => "Activity",
            Self::Rules => "Rules",
            Self::Doctor => "Doctor",
            Self::Profiles => "Profiles",
            Self::Settings => "Prefs",
        }
    }

    pub const fn can_hide(self) -> bool {
        !matches!(self, Self::Settings)
    }

    pub const fn from_sub_page(page: usize) -> Self {
        match page {
            HOME => Self::Home,
            PROXIES => Self::Proxies,
            ACTIVITY => Self::Activity,
            RULES => Self::Rules,
            DOCTOR => Self::Doctor,
            PROFILES => Self::Profiles,
            SETTINGS => Self::Settings,
            _ => Self::Home,
        }
    }

    pub const fn default_sub_page(self) -> usize {
        match self {
            Self::Home => HOME,
            Self::Proxies => PROXIES,
            Self::Activity => ACTIVITY,
            Self::Rules => RULES,
            Self::Doctor => DOCTOR,
            Self::Profiles => PROFILES,
            Self::Settings => SETTINGS,
        }
    }

    pub const fn catalog_modules(self) -> &'static [ModuleId] {
        match self {
            Self::Home => &[
                ModuleId::Status,
                ModuleId::Kpi,
                ModuleId::TrafficChart,
                ModuleId::TopHosts,
                ModuleId::Events,
                ModuleId::Monitor,
            ],
            Self::Proxies => &[
                ModuleId::ProxyGroups,
                ModuleId::Nodes,
                ModuleId::NodeTest,
            ],
            Self::Activity => &[
                ModuleId::Connections,
                ModuleId::Dns,
                ModuleId::Logs,
            ],
            Self::Rules => &[ModuleId::Rules, ModuleId::RuleSimulator],
            Self::Doctor => &[ModuleId::Doctor, ModuleId::NetworkTools],
            Self::Profiles => &[ModuleId::Profiles, ModuleId::ConfigEditor],
            Self::Settings => &[ModuleId::Settings],
        }
    }

    pub fn default_page_layout(self) -> PageLayout {
        let modules = match self {
            Self::Home => vec![
                ModuleSlot::shown(ModuleId::Status),
                ModuleSlot::shown(ModuleId::Kpi),
                ModuleSlot::shown(ModuleId::TrafficChart),
                ModuleSlot::shown(ModuleId::TopHosts),
                ModuleSlot::shown(ModuleId::Events),
                ModuleSlot::hidden(ModuleId::Monitor),
            ],
            Self::Proxies => vec![
                ModuleSlot::shown(ModuleId::ProxyGroups),
                ModuleSlot::shown(ModuleId::Nodes),
                ModuleSlot::shown(ModuleId::NodeTest),
            ],
            Self::Activity => vec![
                ModuleSlot::shown(ModuleId::Connections),
                ModuleSlot::shown(ModuleId::Dns),
                ModuleSlot::shown(ModuleId::Logs),
            ],
            Self::Rules => vec![
                ModuleSlot::shown(ModuleId::Rules),
                ModuleSlot::shown(ModuleId::RuleSimulator),
            ],
            Self::Doctor => vec![
                ModuleSlot::shown(ModuleId::Doctor),
                ModuleSlot::shown(ModuleId::NetworkTools),
            ],
            Self::Profiles => vec![
                ModuleSlot::shown(ModuleId::Profiles),
                ModuleSlot::shown(ModuleId::ConfigEditor),
            ],
            Self::Settings => vec![ModuleSlot::shown(ModuleId::Settings)],
        };
        PageLayout {
            id: self,
            visible: true,
            modules,
        }
    }
}

/// Reusable UI module identifiers per Stage 3 pure-client page.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleId {
    Status,
    Kpi,
    TrafficChart,
    TopHosts,
    Events,
    Monitor,
    ProxyGroups,
    Nodes,
    NodeTest,
    Connections,
    Dns,
    Logs,
    Rules,
    RuleSimulator,
    Doctor,
    NetworkTools,
    Profiles,
    ConfigEditor,
    Settings,
}

impl ModuleId {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Kpi => "kpi",
            Self::TrafficChart => "traffic_chart",
            Self::TopHosts => "top_hosts",
            Self::Events => "events",
            Self::Monitor => "monitor",
            Self::ProxyGroups => "proxy_groups",
            Self::Nodes => "nodes",
            Self::NodeTest => "node_test",
            Self::Connections => "connections",
            Self::Dns => "dns",
            Self::Logs => "logs",
            Self::Rules => "rules",
            Self::RuleSimulator => "rule_simulator",
            Self::Doctor => "doctor",
            Self::NetworkTools => "network_tools",
            Self::Profiles => "profiles",
            Self::ConfigEditor => "config_editor",
            Self::Settings => "settings",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim() {
            "status" => Some(Self::Status),
            "kpi" => Some(Self::Kpi),
            "traffic_chart" => Some(Self::TrafficChart),
            "top_hosts" => Some(Self::TopHosts),
            "events" => Some(Self::Events),
            "monitor" => Some(Self::Monitor),
            "proxy_groups" => Some(Self::ProxyGroups),
            "nodes" => Some(Self::Nodes),
            "node_test" => Some(Self::NodeTest),
            "connections" => Some(Self::Connections),
            "dns" => Some(Self::Dns),
            "logs" => Some(Self::Logs),
            "rules" => Some(Self::Rules),
            "rule_simulator" => Some(Self::RuleSimulator),
            "doctor" => Some(Self::Doctor),
            "network_tools" => Some(Self::NetworkTools),
            "profiles" => Some(Self::Profiles),
            "config_editor" => Some(Self::ConfigEditor),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }

    /// Translation key for module display name.
    pub const fn title_key(self) -> &'static str {
        match self {
            Self::Status => "Running status",
            Self::Kpi => "KPI metrics",
            Self::TrafficChart => "Traffic chart",
            Self::TopHosts => "Top Hosts",
            Self::Events => "Recent events",
            Self::Monitor => "System monitor",
            Self::ProxyGroups => "Proxy groups",
            Self::Nodes => "Nodes",
            Self::NodeTest => "Node test",
            Self::Connections => "Connections",
            Self::Dns => "DNS",
            Self::Logs => "Logs",
            Self::Rules => "Rules",
            Self::RuleSimulator => "Rule simulator",
            Self::Doctor => "Doctor",
            Self::NetworkTools => "Network tools",
            Self::Profiles => "Summary",
            Self::ConfigEditor => "TOML source",
            Self::Settings => "Basic settings",
        }
    }

    pub const fn activity_subview(self) -> Option<ActivitySubview> {
        match self {
            Self::Connections => Some(ActivitySubview::Connections),
            Self::Dns => Some(ActivitySubview::Dns),
            Self::Logs => Some(ActivitySubview::Logs),
            _ => None,
        }
    }

    pub const fn sub_page(self) -> Option<usize> {
        match self {
            Self::Connections => Some(ACTIVITY),
            Self::Dns => Some(ACTIVITY),
            Self::Logs => Some(ACTIVITY),
            _ => None,
        }
    }

    pub const fn can_hide_on_page(self, page: PageId) -> bool {
        !(matches!(page, PageId::Settings) && matches!(self, Self::Settings))
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ModuleSlot {
    pub id: ModuleId,
    #[serde(default = "default_true")]
    pub visible: bool,
}

const fn default_true() -> bool {
    true
}

impl ModuleSlot {
    pub const fn shown(id: ModuleId) -> Self {
        Self { id, visible: true }
    }

    pub const fn hidden(id: ModuleId) -> Self {
        Self { id, visible: false }
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct PageLayout {
    pub id: PageId,
    #[serde(default = "default_true")]
    pub visible: bool,
    #[serde(default)]
    pub modules: Vec<ModuleSlot>,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct UiLayout {
    pub version: u32,
    pub pages: Vec<PageLayout>,
}

impl Default for UiLayout {
    fn default() -> Self {
        Self {
            version: UI_LAYOUT_VERSION,
            pages: PageId::ALL
                .into_iter()
                .map(PageId::default_page_layout)
                .collect(),
        }
    }
}

impl UiLayout {
    pub fn normalize(&mut self) {
        if self.version == 0 {
            self.version = UI_LAYOUT_VERSION;
        }
        let mut normalized_pages: Vec<PageLayout> = Vec::with_capacity(PageId::ALL.len());
        for mut page in std::mem::take(&mut self.pages) {
            if normalized_pages.iter().any(|p| p.id == page.id) {
                continue;
            }
            normalize_page_modules(&mut page);
            if !page.id.can_hide() {
                page.visible = true;
            }
            normalized_pages.push(page);
        }
        for id in PageId::ALL {
            if !normalized_pages.iter().any(|p| p.id == id) {
                normalized_pages.push(id.default_page_layout());
            }
        }
        if !normalized_pages
            .iter()
            .any(|p| p.id != PageId::Settings && p.visible)
        {
            if let Some(home) = normalized_pages
                .iter_mut()
                .find(|p| p.id == PageId::Home)
            {
                home.visible = true;
            }
        }
        self.pages = normalized_pages;
    }

    pub fn normalized(mut self) -> Self {
        self.normalize();
        self
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn page(&self, id: PageId) -> Option<&PageLayout> {
        self.pages.iter().find(|p| p.id == id)
    }

    pub fn page_mut(&mut self, id: PageId) -> Option<&mut PageLayout> {
        self.pages.iter_mut().find(|p| p.id == id)
    }

    pub fn visible_pages(&self) -> Vec<PageId> {
        self.pages
            .iter()
            .filter(|p| p.visible)
            .map(|p| p.id)
            .collect()
    }

    pub fn visible_modules(&self, page: PageId) -> Vec<ModuleId> {
        self.page(page)
            .map(|p| {
                p.modules
                    .iter()
                    .filter(|m| m.visible)
                    .map(|m| m.id)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn visible_segment_sub_pages(&self, page: PageId) -> Vec<(ModuleId, usize)> {
        self.visible_modules(page)
            .into_iter()
            .filter_map(|m| m.sub_page().map(|sub| (m, sub)))
            .collect()
    }

    pub fn visible_activity_subviews(&self) -> Vec<(ModuleId, ActivitySubview)> {
        self.visible_modules(PageId::Activity)
            .into_iter()
            .filter_map(|m| m.activity_subview().map(|sub| (m, sub)))
            .collect()
    }

    pub fn is_module_visible(&self, page: PageId, module: ModuleId) -> bool {
        self.page(page)
            .and_then(|p| p.modules.iter().find(|m| m.id == module))
            .is_some_and(|m| m.visible)
    }

    pub fn toggle_page_visible(&mut self, id: PageId) {
        if !id.can_hide() {
            return;
        }
        let visible_other_count = self
            .pages
            .iter()
            .filter(|p| p.id != PageId::Settings && p.visible)
            .count();
        if let Some(page) = self.page_mut(id) {
            if page.visible && visible_other_count <= 1 {
                return;
            }
            page.visible = !page.visible;
        }
        self.normalize();
    }

    pub fn move_page(&mut self, id: PageId, delta: isize) {
        let Some(idx) = self.pages.iter().position(|p| p.id == id) else {
            return;
        };
        let target = idx as isize + delta;
        if target < 0 || target >= self.pages.len() as isize {
            return;
        }
        self.pages.swap(idx, target as usize);
    }

    pub fn toggle_module_visible(&mut self, page_id: PageId, module_id: ModuleId) {
        if !module_id.can_hide_on_page(page_id) {
            return;
        }
        if let Some(page) = self.page_mut(page_id) {
            let visible_sub_count = page
                .modules
                .iter()
                .filter(|m| m.visible && m.id.activity_subview().is_some())
                .count();
            if let Some(slot) = page.modules.iter_mut().find(|m| m.id == module_id) {
                if slot.visible
                    && page_id == PageId::Activity
                    && slot.id.activity_subview().is_some()
                    && visible_sub_count <= 1
                {
                    return;
                }
                slot.visible = !slot.visible;
            }
        }
        self.normalize();
    }

    pub fn move_module(&mut self, page_id: PageId, module_id: ModuleId, delta: isize) {
        let Some(page) = self.page_mut(page_id) else {
            return;
        };
        let Some(idx) = page.modules.iter().position(|m| m.id == module_id) else {
            return;
        };
        let target = idx as isize + delta;
        if target < 0 || target >= page.modules.len() as isize {
            return;
        }
        page.modules.swap(idx, target as usize);
    }
}

fn normalize_page_modules(page: &mut PageLayout) {
    let catalog = page.id.catalog_modules();
    let mut result: Vec<ModuleSlot> = Vec::with_capacity(catalog.len());
    for slot in std::mem::take(&mut page.modules) {
        if !catalog.contains(&slot.id) || result.iter().any(|m| m.id == slot.id) {
            continue;
        }
        let mut s = slot;
        if !s.id.can_hide_on_page(page.id) {
            s.visible = true;
        }
        result.push(s);
    }
    for &cid in catalog {
        if !result.iter().any(|m| m.id == cid) {
            result.push(ModuleSlot::hidden(cid));
        }
    }
    if page.id == PageId::Activity
        && !result
            .iter()
            .any(|m| m.visible && m.id.activity_subview().is_some())
    {
        if let Some(first) = result
            .iter_mut()
            .find(|m| m.id.activity_subview().is_some())
        {
            first.visible = true;
        }
    }
    page.modules = result;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_layout_matches_stage3_pure_client_spec() {
        let layout = UiLayout::default();
        assert_eq!(layout.visible_pages(), PageId::ALL.to_vec());
        assert_eq!(
            layout.visible_modules(PageId::Home),
            vec![
                ModuleId::Status,
                ModuleId::Kpi,
                ModuleId::TrafficChart,
                ModuleId::TopHosts,
                ModuleId::Events,
            ]
        );
        assert!(!layout.is_module_visible(PageId::Home, ModuleId::Monitor));
        assert_eq!(
            layout.visible_activity_subviews(),
            vec![
                (ModuleId::Connections, ActivitySubview::Connections),
                (ModuleId::Dns, ActivitySubview::Dns),
                (ModuleId::Logs, ActivitySubview::Logs),
            ]
        );
        assert_eq!(
            layout.visible_segment_sub_pages(PageId::Activity),
            vec![
                (ModuleId::Connections, ACTIVITY),
                (ModuleId::Dns, ACTIVITY),
                (ModuleId::Logs, ACTIVITY),
            ]
        );
    }

    #[test]
    fn normalize_enforces_invariants_and_deduplicates() {
        let mut layout = UiLayout {
            version: 0,
            pages: vec![
                PageLayout {
                    id: PageId::Settings,
                    visible: false,
                    modules: vec![
                        ModuleSlot::hidden(ModuleId::Settings),
                        ModuleSlot::shown(ModuleId::Connections),
                    ],
                },
                PageLayout {
                    id: PageId::Activity,
                    visible: false,
                    modules: vec![
                        ModuleSlot::hidden(ModuleId::Connections),
                        ModuleSlot::hidden(ModuleId::Dns),
                        ModuleSlot::hidden(ModuleId::Logs),
                    ],
                },
                PageLayout {
                    id: PageId::Home,
                    visible: false,
                    modules: vec![ModuleSlot::shown(ModuleId::Events)],
                },
            ],
        };
        layout.normalize();
        assert_eq!(layout.version, UI_LAYOUT_VERSION);
        assert_eq!(layout.pages.len(), 7);
        assert!(layout.page(PageId::Settings).unwrap().visible);
        assert!(layout.is_module_visible(PageId::Settings, ModuleId::Settings));
        // At least 1 non-settings page forced visible
        assert!(layout
            .pages
            .iter()
            .any(|p| p.id != PageId::Settings && p.visible));
        // Activity must keep at least 1 visible sub-segment
        assert_eq!(layout.visible_activity_subviews().len(), 1);
    }

    #[test]
    fn toggle_and_reorder_preserve_safety_guards() {
        let mut layout = UiLayout::default();
        layout.toggle_page_visible(PageId::Settings);
        assert!(layout.page(PageId::Settings).unwrap().visible);

        for page in [
            PageId::Proxies,
            PageId::Activity,
            PageId::Rules,
            PageId::Doctor,
            PageId::Profiles,
            PageId::Home,
        ] {
            layout.toggle_page_visible(page);
        }
        assert!(layout.page(PageId::Home).unwrap().visible);

        // Cannot hide last visible sub-segment on Activity
        layout.toggle_module_visible(PageId::Activity, ModuleId::Connections);
        layout.toggle_module_visible(PageId::Activity, ModuleId::Dns);
        layout.toggle_module_visible(PageId::Activity, ModuleId::Logs);
        assert_eq!(layout.visible_activity_subviews().len(), 1);

        layout.move_page(PageId::Activity, -1);
        assert_eq!(layout.pages[1].id, PageId::Activity);

        layout.move_module(PageId::Home, ModuleId::TopHosts, -1);
        assert_eq!(
            layout.page(PageId::Home).unwrap().modules[2].id,
            ModuleId::TopHosts
        );

        layout.reset();
        assert_eq!(layout, UiLayout::default());
    }

    #[test]
    fn serde_roundtrip_and_unknown_field_tolerant() {
        let mut layout = UiLayout::default();
        layout.move_page(PageId::Profiles, -1);
        layout.toggle_module_visible(PageId::Home, ModuleId::Monitor);
        let json = serde_json::to_string(&layout).unwrap();
        let mut decoded: UiLayout = serde_json::from_str(&json).unwrap();
        decoded.normalize();
        assert_eq!(decoded, layout);

        // Unknown fields on UiLayout / PageLayout / ModuleSlot are ignored cleanly.
        let with_extra = r#"{
            "version": 1,
            "future_flag": true,
            "pages": [
                {
                    "id": "home",
                    "visible": true,
                    "extra_page_prop": 123,
                    "modules": [
                        { "id": "status", "visible": true, "extra_slot": "ok" }
                    ]
                }
            ]
        }"#;
        let mut decoded_extra: UiLayout = serde_json::from_str(with_extra).unwrap();
        decoded_extra.normalize();
        assert_eq!(decoded_extra.pages.len(), 7);
        assert!(decoded_extra.is_module_visible(PageId::Home, ModuleId::Status));
    }
}
