//! View model for `6:配置档 (Profiles)`: auto-fetching `Query::InspectProfile` on selection.
use astra_ipc::management::v2::ProfileInspection;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProfilesSubview {
    #[default]
    Summary,
    Editor,
    History,
}

impl ProfilesSubview {
    pub fn next(self) -> Self {
        match self {
            Self::Summary => Self::Editor,
            Self::Editor => Self::History,
            Self::History => Self::Summary,
        }
    }
    pub fn prev(self) -> Self {
        match self {
            Self::Summary => Self::History,
            Self::Editor => Self::Summary,
            Self::History => Self::Editor,
        }
    }
    pub fn index(self) -> usize {
        match self {
            Self::Summary => 0,
            Self::Editor => 1,
            Self::History => 2,
        }
    }
    pub fn from_index(idx: usize) -> Self {
        match idx % 3 {
            0 => Self::Summary,
            1 => Self::Editor,
            _ => Self::History,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProfilesState {
    pub subview: ProfilesSubview,
    pub inspected_name: Option<String>,
    pub inspection: Option<ProfileInspection>,
    pub inspect_loading: bool,
    pub inspect_error: Option<String>,
    pub filter: String,
    pub filtering: bool,
}

impl ProfilesState {
    pub fn clear(&mut self) {
        self.inspected_name = None;
        self.inspection = None;
        self.inspect_loading = false;
        self.inspect_error = None;
    }

    pub fn set_inspection(&mut self, report: ProfileInspection) {
        self.inspected_name = Some(report.instance.clone());
        self.inspection = Some(report);
        self.inspect_loading = false;
        self.inspect_error = None;
    }
}

impl crate::client::state::Client {
    pub fn select_profile_index(&mut self, index: usize) -> crate::client::state::Input {
        if self.rows.is_empty() {
            self.selected_profile = 0;
            self.profiles.clear();
            return crate::client::state::Input::Idle;
        }
        self.selected_profile = index.min(self.rows.len() - 1);
        let name = self.rows[self.selected_profile].instance.name.clone();
        if self.profiles.inspected_name.as_deref() != Some(name.as_str()) {
            self.profiles.inspect_loading = true;
            self.profiles.inspect_error = None;
            return crate::client::state::Input::Run(
                crate::client::protocol::Action::InspectProfile(name),
                None,
            );
        }
        crate::client::state::Input::Idle
    }

    pub fn activate_selected_profile(&mut self, force: bool) -> crate::client::state::Input {
        let Some(row) = self.selected().cloned() else {
            return crate::client::state::Input::Idle;
        };
        self.active_profile = Some(row.instance.name.clone());
        crate::client::state::Input::Run(
            crate::client::protocol::Action::ActivateProfile {
                name: row.instance.name,
                force,
            },
            None,
        )
    }

    pub fn toggle_selected_autostart(&mut self) -> crate::client::state::Input {
        let Some(row) = self.selected().cloned() else {
            return crate::client::state::Input::Idle;
        };
        let current = self
            .details
            .get(&row.instance.name)
            .is_some_and(|d| d.auto_start);
        crate::client::state::Input::Run(
            crate::client::protocol::Action::SetAutoStart {
                name: row.instance.name,
                enabled: !current,
            },
            None,
        )
    }
}

