//! View model for `4:规则 (Rules)`: Structured/Toml/Diff subviews, atomic rule ops,
//! debounced `DryRunSave` impact summary, and `ExplainRoute` simulator with Fake-IP interception.
use astra_ipc::management::v2::DryRunOutcome;
use astra_model::control::RouteExplanation;
use std::time::{Duration, Instant};

pub const DRY_RUN_DEBOUNCE: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RulesSubview {
    #[default]
    Rules,
    Toml,
    Diff,
    RouteTest,
}

impl RulesSubview {
    pub fn next(self) -> Self {
        match self {
            Self::Rules => Self::Toml,
            Self::Toml => Self::Diff,
            Self::Diff => Self::RouteTest,
            Self::RouteTest => Self::Rules,
        }
    }
    pub fn prev(self) -> Self {
        match self {
            Self::Rules => Self::RouteTest,
            Self::Toml => Self::Rules,
            Self::Diff => Self::Toml,
            Self::RouteTest => Self::Diff,
        }
    }
    pub fn index(self) -> usize {
        match self {
            Self::Rules => 0,
            Self::Toml => 1,
            Self::Diff => 2,
            Self::RouteTest => 3,
        }
    }
    pub fn from_index(idx: usize) -> Self {
        match idx % 4 {
            0 => Self::Rules,
            1 => Self::Toml,
            2 => Self::Diff,
            _ => Self::RouteTest,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DryRunState {
    pub dirty_since: Option<Instant>,
    pub last_checked_hash: Option<u64>,
    pub in_flight: bool,
    pub outcome: Option<DryRunOutcome>,
    pub error: Option<String>,
}

impl DryRunState {
    pub fn mark_dirty(&mut self) {
        self.dirty_since = Some(Instant::now());
    }

    pub fn should_dispatch(&self, current_hash: u64, now: Instant) -> bool {
        !self.in_flight
            && self.last_checked_hash != Some(current_hash)
            && self
                .dirty_since
                .is_some_and(|at| now.saturating_duration_since(at) >= DRY_RUN_DEBOUNCE)
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExplainSimulatorState {
    pub input: String,
    pub loading: bool,
    pub result: Option<RouteExplanation>,
    pub error: Option<String>,
}

impl ExplainSimulatorState {
    pub fn validate_input(&self) -> Result<astra_model::RouteRequest, String> {
        crate::client::explanation::request(&self.input).map_err(|e| format!("{e:#}"))
    }
}

#[derive(Debug, Clone, Default)]
pub struct RulesState {
    pub subview: RulesSubview,
    pub dry_run: DryRunState,
    pub simulator: ExplainSimulatorState,
    pub selected_rule_index: Option<usize>,
}

impl RulesState {
    pub fn cycle_subview(&mut self) {
        self.subview = self.subview.next();
    }
}

impl crate::client::state::Client {
    pub fn cycle_rules_subview(&mut self) {
        self.rules.cycle_subview();
    }

    pub fn atomic_add_rule(
        &mut self,
        rule: astra_ipc::management::v2::RuleSpec,
        position: Option<usize>,
    ) -> crate::client::state::Input {
        let Some(name) = self.active_core().map(|r| r.instance.name.clone()) else {
            return crate::client::state::Input::Idle;
        };
        crate::client::state::Input::Run(
            crate::client::protocol::Action::AddRule {
                name,
                rule,
                position,
            },
            None,
        )
    }

    pub fn atomic_update_rule(
        &mut self,
        index: usize,
        rule: astra_ipc::management::v2::RuleSpec,
    ) -> crate::client::state::Input {
        let Some(name) = self.active_core().map(|r| r.instance.name.clone()) else {
            return crate::client::state::Input::Idle;
        };
        crate::client::state::Input::Run(
            crate::client::protocol::Action::UpdateRule { name, index, rule },
            None,
        )
    }

    pub fn atomic_delete_rule(&mut self, index: usize) -> crate::client::state::Input {
        let Some(name) = self.active_core().map(|r| r.instance.name.clone()) else {
            return crate::client::state::Input::Idle;
        };
        crate::client::state::Input::Run(
            crate::client::protocol::Action::DeleteRule { name, index },
            None,
        )
    }

    pub fn atomic_move_rule(
        &mut self,
        from_index: usize,
        to_index: usize,
    ) -> crate::client::state::Input {
        let Some(name) = self.active_core().map(|r| r.instance.name.clone()) else {
            return crate::client::state::Input::Idle;
        };
        crate::client::state::Input::Run(
            crate::client::protocol::Action::MoveRule {
                name,
                from_index,
                to_index,
            },
            None,
        )
    }

    pub fn trigger_dry_run_save(&mut self) -> crate::client::state::Input {
        use astra_ipc::management::v2::{BundleFileWrite, FileScope};
        let Some((name, files)) = self.active_editor().map(|editor| {
            let scope = match editor.scope {
                crate::client::editor::EditorScope::Config => FileScope::Config,
                crate::client::editor::EditorScope::Nodes => FileScope::Nodes,
                crate::client::editor::EditorScope::Routing => FileScope::Routing,
            };
            let files = vec![BundleFileWrite {
                scope,
                path: editor.source_path.clone(),
                original: editor.original_for_save(),
                text: editor.text(),
            }];
            (editor.name.clone(), files)
        }) else {
            return crate::client::state::Input::Idle;
        };
        self.rules.dry_run.in_flight = true;
        self.rules.dry_run.error = None;
        crate::client::state::Input::Run(
            crate::client::protocol::Action::DryRunSave { name, files },
            None,
        )
    }

    pub fn submit_explain_simulator(&mut self) -> crate::client::state::Input {
        let Some(name) = self.active_core().map(|r| r.instance.name.clone()) else {
            self.rules.simulator.error = Some("当前没有激活配置档".into());
            return crate::client::state::Input::Idle;
        };
        match self.rules.simulator.validate_input() {
            Ok(request) => {
                self.rules.simulator.loading = true;
                self.rules.simulator.error = None;
                crate::client::state::Input::Run(
                    crate::client::protocol::Action::ExplainRoute { name, request },
                    None,
                )
            }
            Err(error) => {
                self.rules.simulator.error = Some(error);
                crate::client::state::Input::Idle
            }
        }
    }
}

