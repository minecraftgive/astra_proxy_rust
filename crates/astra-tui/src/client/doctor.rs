//! View model for `5:诊断 (Doctor)`: Health checks (`incomplete` banner, `ApplyFix` diff preview,
//! `x` ignore finding) and A/B path comparison diagnostics.
use astra_ipc::management::v2::{HealthCheckItem, HealthReport, HealthSeverity};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DoctorSubview {
    #[default]
    Health,
    NodeTest,
    NetTools,
}

impl DoctorSubview {
    pub fn next(self) -> Self {
        match self {
            Self::Health => Self::NodeTest,
            Self::NodeTest => Self::NetTools,
            Self::NetTools => Self::Health,
        }
    }
    pub fn prev(self) -> Self {
        match self {
            Self::Health => Self::NetTools,
            Self::NodeTest => Self::Health,
            Self::NetTools => Self::NodeTest,
        }
    }
    pub fn toggle(self) -> Self {
        self.next()
    }
    pub fn index(self) -> usize {
        match self {
            Self::Health => 0,
            Self::NodeTest => 1,
            Self::NetTools => 2,
        }
    }
    pub fn from_index(idx: usize) -> Self {
        match idx % 3 {
            0 => Self::Health,
            1 => Self::NodeTest,
            _ => Self::NetTools,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DoctorState {
    pub subview: DoctorSubview,
    pub report: Option<HealthReport>,
    pub loading: bool,
    pub error: Option<String>,
    pub selected: usize,
    pub detail_open: bool,
    pub ignored_ids: BTreeSet<String>,
}

impl DoctorState {
    pub fn toggle_subview(&mut self) {
        self.subview = self.subview.toggle();
    }

    pub fn set_report(&mut self, report: HealthReport) {
        self.report = Some(report);
        self.loading = false;
        self.error = None;
        let max = self.visible_items().len().saturating_sub(1);
        self.selected = self.selected.min(max);
    }

    pub fn visible_items(&self) -> Vec<&HealthCheckItem> {
        let Some(report) = &self.report else {
            return Vec::new();
        };
        let mut items: Vec<&HealthCheckItem> = report
            .items
            .iter()
            .filter(|item| !self.ignored_ids.contains(&item.id))
            .collect();
        // Sort most severe first (Error -> Warn -> Ok).
        items.sort_by_key(|a| std::cmp::Reverse(a.severity));
        items
    }

    pub fn selected_item(&self) -> Option<&HealthCheckItem> {
        self.visible_items().get(self.selected).copied()
    }

    pub fn ignore_selected(&mut self) -> Option<String> {
        let id = self.selected_item()?.id.clone();
        self.ignored_ids.insert(id.clone());
        let max = self.visible_items().len().saturating_sub(1);
        self.selected = self.selected.min(max);
        Some(id)
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        let (mut ok, mut warn, mut err) = (0, 0, 0);
        for item in self.visible_items() {
            match item.severity {
                HealthSeverity::Ok => ok += 1,
                HealthSeverity::Warn => warn += 1,
                HealthSeverity::Error => err += 1,
            }
        }
        (ok, warn, err)
    }

    pub fn is_incomplete(&self) -> bool {
        self.report.as_ref().is_some_and(|r| r.incomplete)
    }
}

impl crate::client::state::Client {
    pub fn toggle_doctor_subview(&mut self) {
        self.doctor.toggle_subview();
    }

    pub fn recheck_health(&mut self) -> crate::client::state::Input {
        let Some(name) = self.active_core().map(|r| r.instance.name.clone()) else {
            return crate::client::state::Input::Idle;
        };
        self.doctor.loading = true;
        self.doctor.error = None;
        crate::client::state::Input::Run(crate::client::protocol::Action::Health(name), None)
    }

    pub fn apply_selected_health_fix(&mut self) -> crate::client::state::Input {
        let Some(name) = self.active_core().map(|r| r.instance.name.clone()) else {
            return crate::client::state::Input::Idle;
        };
        let Some(fix_id) = self
            .doctor
            .selected_item()
            .and_then(|item| item.fix_id.clone())
        else {
            self.message = "当前诊断项没有可执行的自动修复".into();
            return crate::client::state::Input::Idle;
        };
        crate::client::state::Input::Run(
            crate::client::protocol::Action::ApplyFix { name, fix_id },
            None,
        )
    }

    pub fn ignore_selected_finding(&mut self) {
        if let Some(id) = self.doctor.ignore_selected() {
            self.message = format!("已忽略诊断项: {id}");
        }
    }
}

