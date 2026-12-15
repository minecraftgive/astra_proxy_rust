use serde::{Deserialize, Serialize};

use crate::client::navigation::{
    CONNECTIONS, DIAGNOSTICS, DNS, LOGS, MONITOR, OVERVIEW, PROFILES, PROXIES, RULES, SETTINGS,
};

pub const UI_LAYOUT_VERSION: u32 = 2;

/// Unified 10-page Information Architecture (DESIGN.md §1.1).
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageId {
    #[serde(alias = "home")]
    Overview,
    Proxies,
    #[serde(alias = "activity", alias = "traffic")]
    Connections,
    Dns,
    Rules,
    #[serde(alias = "config")]
    Profiles,
    Logs,
    Monitor,
    #[serde(alias = "doctor")]
    Diagnostics,
    Settings,
}

impl PageId {
    pub const ALL: [Self; 10] = [
        Self::Overview,
        Self::Proxies,
        Self::Connections,
        Self::Dns,
        Self::Rules,
        Self::Profiles,
        Self::Logs,
        Self::Monitor,
        Self::Diagnostics,
        Self::Settings,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Proxies => "proxies",
            Self::Connections => "connections",
            Self::Dns => "dns",
            Self::Rules => "rules",
            Self::Profiles => "profiles",
            Self::Logs => "logs",
            Self::Monitor => "monitor",
            Self::Diagnostics => "diagnostics",
            Self::Settings => "settings",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim() {
            "overview" | "home" | "dashboard" => Some(Self::Overview),
            "proxies" | "nodes" => Some(Self::Proxies),
            "connections" | "activity" | "traffic" => Some(Self::Connections),
            "dns" => Some(Self::Dns),
            "rules" => Some(Self::Rules),
            "profiles" | "config" => Some(Self::Profiles),
            "logs" => Some(Self::Logs),
            "monitor" => Some(Self::Monitor),
            "diagnostics" | "doctor" | "health" => Some(Self::Diagnostics),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }

    /// Translation key for full page title (DESIGN.md §1.1).
    pub const fn title_key(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Proxies => "Proxies",
            Self::Connections => "Connections",
            Self::Dns => "DNS",
            Self::Rules => "Rules",
            Self::Profiles => "Profiles",
            Self::Logs => "Logs",
            Self::Monitor => "Monitor",
            Self::Diagnostics => "Diagnostics",
            Self::Settings => "Settings",
        }
    }

    /// Translation key for compact page title (DESIGN.md §1.1).
    pub const fn short_title_key(self) -> &'static str {
        match self {
            Self::Overview => "Home",
            Self::Proxies => "Proxies",
            Self::Connections => "Conns",
            Self::Dns => "DNS",
            Self::Rules => "Rules",
            Self::Profiles => "Profiles",
            Self::Logs => "Logs",
            Self::Monitor => "Monitor",
            Self::Diagnostics => "Diag",
            Self::Settings => "Prefs",
        }
    }

    /// Sidebar section group label (DESIGN.md §1.2).
    pub const fn group_key(self) -> &'static str {
        match self {
            Self::Overview | Self::Proxies | Self::Connections | Self::Dns => "Live",
            Self::Rules | Self::Profiles => "Configure",
            Self::Logs | Self::Monitor | Self::Diagnostics => "Inspect",
            Self::Settings => "Settings",
        }
    }

    /// Whether this page is available in Direct Core mode (`--core-socket`, DESIGN.md §1.4).
    pub const fn allowed_in_direct_core(self) -> bool {
        matches!(
            self,
            Self::Overview
                | Self::Proxies
                | Self::Connections
                | Self::Dns
                | Self::Rules
                | Self::Monitor
                | Self::Settings
        )
    }

    pub const fn can_hide(self) -> bool {
        !matches!(self, Self::Settings)
    }

    pub const fn from_sub_page(page: usize) -> Self {
        match page {
            OVERVIEW => Self::Overview,
            PROXIES => Self::Proxies,
            CONNECTIONS => Self::Connections,
            DNS => Self::Dns,
            RULES => Self::Rules,
            PROFILES => Self::Profiles,
            LOGS => Self::Logs,
            MONITOR => Self::Monitor,
            DIAGNOSTICS => Self::Diagnostics,
            SETTINGS => Self::Settings,
            _ => Self::Overview,
        }
    }

    pub const fn default_sub_page(self) -> usize {
        match self {
            Self::Overview => OVERVIEW,
            Self::Proxies => PROXIES,
            Self::Connections => CONNECTIONS,
            Self::Dns => DNS,
            Self::Rules => RULES,
            Self::Profiles => PROFILES,
            Self::Logs => LOGS,
            Self::Monitor => MONITOR,
            Self::Diagnostics => DIAGNOSTICS,
            Self::Settings => SETTINGS,
        }
    }

    pub const fn catalog_modules(self) -> &'static [ModuleId] {
        match self {
            Self::Overview => &[
                ModuleId::Status,
                ModuleId::Traffic,
                ModuleId::Kpis,
                ModuleId::Groups,
                ModuleId::TopHosts,
                ModuleId::Events,
                ModuleId::Monitor,
                ModuleId::Listeners,
            ],
            Self::Proxies => &[ModuleId::Groups, ModuleId::Nodes],
            Self::Connections => &[ModuleId::Connections],
            Self::Dns => &[ModuleId::Dns],
            Self::Rules => &[ModuleId::Rules, ModuleId::RouteTest],
            Self::Profiles => &[ModuleId::Profiles, ModuleId::ConfigEditor],
            Self::Logs => &[ModuleId::Logs],
            Self::Monitor => &[ModuleId::Monitor],
            Self::Diagnostics => &[ModuleId::Health, ModuleId::NodeTest, ModuleId::NetTools],
            Self::Settings => &[ModuleId::Settings],
        }
    }

    pub fn default_page_layout(self) -> PageLayout {
        let modules = match self {
            Self::Overview => vec![
                ModuleSlot::shown(ModuleId::Status),
                ModuleSlot::shown(ModuleId::Traffic),
                ModuleSlot::shown(ModuleId::Kpis),
                ModuleSlot::shown(ModuleId::Groups),
                ModuleSlot::shown(ModuleId::TopHosts),
                ModuleSlot::shown(ModuleId::Events),
                ModuleSlot::hidden(ModuleId::Monitor),
                ModuleSlot::hidden(ModuleId::Listeners),
            ],
            Self::Proxies => vec![
                ModuleSlot::shown(ModuleId::Groups),
                ModuleSlot::shown(ModuleId::Nodes),
            ],
            Self::Connections => vec![ModuleSlot::shown(ModuleId::Connections)],
            Self::Dns => vec![ModuleSlot::shown(ModuleId::Dns)],
            Self::Rules => vec![
                ModuleSlot::shown(ModuleId::Rules),
                ModuleSlot::shown(ModuleId::RouteTest),
            ],
            Self::Profiles => vec![
                ModuleSlot::shown(ModuleId::Profiles),
                ModuleSlot::shown(ModuleId::ConfigEditor),
            ],
            Self::Logs => vec![ModuleSlot::shown(ModuleId::Logs)],
            Self::Monitor => vec![ModuleSlot::shown(ModuleId::Monitor)],
            Self::Diagnostics => vec![
                ModuleSlot::shown(ModuleId::Health),
                ModuleSlot::shown(ModuleId::NodeTest),
                ModuleSlot::shown(ModuleId::NetTools),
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

/// Customizable Overview cards & page module identifiers (DESIGN.md §6).
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleId {
    Status,
    #[serde(alias = "traffic_chart")]
    Traffic,
    #[serde(alias = "kpi")]
    Kpis,
    #[serde(alias = "proxy_groups")]
    Groups,
    TopHosts,
    Events,
    Monitor,
    Listeners,
    Nodes,
    NodeTest,
    Connections,
    Dns,
    Logs,
    Rules,
    #[serde(alias = "rule_simulator")]
    RouteTest,
    #[serde(alias = "doctor")]
    Health,
    #[serde(alias = "network_tools")]
    NetTools,
    Profiles,
    ConfigEditor,
    Settings,
}

impl ModuleId {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Traffic => "traffic",
            Self::Kpis => "kpis",
            Self::Groups => "groups",
            Self::TopHosts => "top_hosts",
            Self::Events => "events",
            Self::Monitor => "monitor",
            Self::Listeners => "listeners",
            Self::Nodes => "nodes",
            Self::NodeTest => "node_test",
            Self::Connections => "connections",
            Self::Dns => "dns",
            Self::Logs => "logs",
            Self::Rules => "rules",
            Self::RouteTest => "route_test",
            Self::Health => "health",
            Self::NetTools => "net_tools",
            Self::Profiles => "profiles",
            Self::ConfigEditor => "config_editor",
            Self::Settings => "settings",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim() {
            "status" => Some(Self::Status),
            "traffic" | "traffic_chart" => Some(Self::Traffic),
            "kpis" | "kpi" => Some(Self::Kpis),
            "groups" | "proxy_groups" => Some(Self::Groups),
            "top_hosts" => Some(Self::TopHosts),
            "events" => Some(Self::Events),
            "monitor" => Some(Self::Monitor),
            "listeners" => Some(Self::Listeners),
            "nodes" => Some(Self::Nodes),
            "node_test" => Some(Self::NodeTest),
            "connections" => Some(Self::Connections),
            "dns" => Some(Self::Dns),
            "logs" => Some(Self::Logs),
            "rules" => Some(Self::Rules),
            "route_test" | "rule_simulator" => Some(Self::RouteTest),
            "health" | "doctor" => Some(Self::Health),
            "net_tools" | "network_tools" => Some(Self::NetTools),
            "profiles" => Some(Self::Profiles),
            "config_editor" => Some(Self::ConfigEditor),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }

    pub const fn title_key(self) -> &'static str {
        match self {
            Self::Status => "Status",
            Self::Traffic => "Traffic",
            Self::Kpis => "KPIs",
            Self::Groups => "Proxy groups",
            Self::TopHosts => "Top hosts",
            Self::Events => "Events",
            Self::Monitor => "Monitor mini",
            Self::Listeners => "Listeners",
            Self::Nodes => "Nodes",
            Self::NodeTest => "Node test",
            Self::Connections => "Connections",
            Self::Dns => "DNS",
            Self::Logs => "Logs",
            Self::Rules => "Rules",
            Self::RouteTest => "Route test",
            Self::Health => "Health",
            Self::NetTools => "Net tools",
            Self::Profiles => "Profiles",
            Self::ConfigEditor => "Editor",
            Self::Settings => "Settings",
        }
    }

    pub const fn can_hide_on_page(self, page: PageId) -> bool {
        match (page, self) {
            (PageId::Settings, Self::Settings) => false,
            // Status hero is always first on Overview and cannot be hidden (DESIGN.md §1.3 & §6).
            (PageId::Overview, Self::Status) => false,
            _ => true,
        }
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
        let migrating_from_v1 = self.version < UI_LAYOUT_VERSION;
        self.version = UI_LAYOUT_VERSION;

        let mut normalized_pages: Vec<PageLayout> = Vec::with_capacity(PageId::ALL.len());
        for mut page in std::mem::take(&mut self.pages) {
            if normalized_pages.iter().any(|p| p.id == page.id) {
                continue;
            }
            normalize_page_modules(&mut page, migrating_from_v1);
            if !page.id.can_hide() {
                page.visible = true;
            }
            normalized_pages.push(page);
        }
        // Insert any missing pages (e.g., Dns/Logs/Monitor added in v2) in canonical IA order.
        for id in PageId::ALL {
            if !normalized_pages.iter().any(|p| p.id == id) {
                let default_page = id.default_page_layout();
                if migrating_from_v1 {
                    // Place new v2 pages at their natural canonical index (before Settings).
                    let target_pos = PageId::ALL
                        .iter()
                        .position(|&p| p == id)
                        .unwrap_or(normalized_pages.len())
                        .min(normalized_pages.len());
                    normalized_pages.insert(target_pos, default_page);
                } else {
                    normalized_pages.push(default_page);
                }
            }
        }
        if !normalized_pages
            .iter()
            .any(|p| p.id != PageId::Settings && p.visible)
        {
            if let Some(overview) = normalized_pages
                .iter_mut()
                .find(|p| p.id == PageId::Overview)
            {
                overview.visible = true;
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
        if id == PageId::Settings {
            return;
        }
        let Some(idx) = self.pages.iter().position(|p| p.id == id) else {
            return;
        };
        let target = idx as isize + delta;
        if target < 0 || target >= self.pages.len() as isize {
            return;
        }
        if self.pages[target as usize].id == PageId::Settings {
            return;
        }
        self.pages.swap(idx, target as usize);
    }

    pub fn toggle_module_visible(&mut self, page_id: PageId, module_id: ModuleId) {
        if !module_id.can_hide_on_page(page_id) {
            return;
        }
        if let Some(page) = self.page_mut(page_id) {
            if let Some(slot) = page.modules.iter_mut().find(|m| m.id == module_id) {
                slot.visible = !slot.visible;
            }
        }
        self.normalize();
    }

    pub fn move_module(&mut self, page_id: PageId, module_id: ModuleId, delta: isize) {
        if page_id == PageId::Overview && module_id == ModuleId::Status {
            return;
        }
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
        if page_id == PageId::Overview && page.modules[target as usize].id == ModuleId::Status {
            return;
        }
        page.modules.swap(idx, target as usize);
    }
}

fn normalize_page_modules(page: &mut PageLayout, migrating_from_v1: bool) {
    let catalog = page.id.catalog_modules();
    let defaults = page.id.default_page_layout().modules;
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
            let default_vis = defaults
                .iter()
                .find(|d| d.id == cid)
                .map(|d| d.visible)
                .unwrap_or(false);
            // When migrating v1 -> v2, new default-visible cards (like Overview Groups) are shown.
            let visible = if migrating_from_v1 {
                default_vis
            } else {
                !cid.can_hide_on_page(page.id) || default_vis
            };
            result.push(ModuleSlot { id: cid, visible });
        }
    }
    // Pin Overview Status hero first (DESIGN.md §1.3).
    if page.id == PageId::Overview {
        if let Some(pos) = result.iter().position(|m| m.id == ModuleId::Status) {
            let mut status = result.remove(pos);
            status.visible = true;
            result.insert(0, status);
        }
    }
    page.modules = result;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_layout_matches_v2_ia() {
        let layout = UiLayout::default();
        assert_eq!(layout.version, UI_LAYOUT_VERSION);
        assert_eq!(layout.visible_pages(), PageId::ALL.to_vec());
        assert_eq!(
            layout.visible_modules(PageId::Overview),
            vec![
                ModuleId::Status,
                ModuleId::Traffic,
                ModuleId::Kpis,
                ModuleId::Groups,
                ModuleId::TopHosts,
                ModuleId::Events,
            ]
        );
        assert!(!layout.is_module_visible(PageId::Overview, ModuleId::Monitor));
        assert!(!layout.is_module_visible(PageId::Overview, ModuleId::Listeners));
    }

    #[test]
    fn v1_layout_migrates_cleanly_to_v2() {
        let v1_json = r#"{
            "version": 1,
            "pages": [
                {
                    "id": "home",
                    "visible": true,
                    "modules": [
                        { "id": "status", "visible": true },
                        { "id": "kpi", "visible": true },
                        { "id": "traffic_chart", "visible": true },
                        { "id": "top_hosts", "visible": true },
                        { "id": "events", "visible": false }
                    ]
                },
                { "id": "activity", "visible": true, "modules": [] },
                { "id": "doctor", "visible": true, "modules": [] },
                { "id": "settings", "visible": false, "modules": [] }
            ]
        }"#;
        let mut decoded: UiLayout = serde_json::from_str(v1_json).unwrap();
        decoded.normalize();
        assert_eq!(decoded.version, 2);
        assert_eq!(decoded.pages.len(), 10);
        assert!(decoded.page(PageId::Settings).unwrap().visible);
        assert!(decoded.is_module_visible(PageId::Overview, ModuleId::Groups));
        assert!(!decoded.is_module_visible(PageId::Overview, ModuleId::Events));
    }

    #[test]
    fn toggle_and_reorder_preserve_safety_guards() {
        let mut layout = UiLayout::default();
        layout.toggle_page_visible(PageId::Settings);
        assert!(layout.page(PageId::Settings).unwrap().visible);

        // Overview Status hero cannot hide or move from index 0.
        layout.toggle_module_visible(PageId::Overview, ModuleId::Status);
        assert!(layout.is_module_visible(PageId::Overview, ModuleId::Status));
        layout.move_module(PageId::Overview, ModuleId::Traffic, -1);
        assert_eq!(
            layout.page(PageId::Overview).unwrap().modules[0].id,
            ModuleId::Status
        );

        layout.move_page(PageId::Connections, -1);
        assert_eq!(layout.pages[1].id, PageId::Connections);

        layout.reset();
        assert_eq!(layout, UiLayout::default());
    }
}
