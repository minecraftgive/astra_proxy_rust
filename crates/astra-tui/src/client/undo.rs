//! Dual-track undo and rollback state:
//! - Track 1 (`TransientUndo`): 8-second in-memory undo for runtime control switches (`u` key).
//! - Track 2 (`PersistentRollback`): disk revision snapshots (`ConfigHistory` / `Rollback` via `Ctrl-Z` / `H`).
use astra_ipc::management::v2::{ConfigRevisionInfo, InboundTakeover};
use astra_model::runtime::{Command, Mode};
use std::time::{Duration, Instant};

pub const TRANSIENT_UNDO_TTL: Duration = Duration::from_secs(8);

#[derive(Debug, Clone)]
pub enum InverseRuntimeOp {
    Select {
        instance: String,
        group: String,
        previous_member: String,
    },
    SetMode {
        instance: String,
        previous_mode: Mode,
    },
    SetChain {
        instance: String,
        group: String,
        previous_members: Option<Vec<String>>,
    },
    InboundTakeover {
        instance: String,
        command: Command,
        previous: InboundTakeover,
    },
}

impl InverseRuntimeOp {
    pub fn instance(&self) -> &str {
        match self {
            Self::Select { instance, .. }
            | Self::SetMode { instance, .. }
            | Self::SetChain { instance, .. }
            | Self::InboundTakeover { instance, .. } => instance,
        }
    }

    pub fn into_command(self) -> Command {
        match self {
            Self::Select {
                group,
                previous_member,
                ..
            } => Command::Select {
                group,
                member: previous_member,
            },
            Self::SetMode { previous_mode, .. } => Command::SetMode(previous_mode),
            Self::SetChain {
                group,
                previous_members,
                ..
            } => Command::SetChain {
                group,
                members: previous_members,
            },
            Self::InboundTakeover { command, .. } => command,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TransientUndo {
    pub label: String,
    pub inverse: InverseRuntimeOp,
    pub created_at: Instant,
    pub expires_at: Instant,
}

impl TransientUndo {
    pub fn new(label: impl Into<String>, inverse: InverseRuntimeOp) -> Self {
        let now = Instant::now();
        Self {
            label: label.into(),
            inverse,
            created_at: now,
            expires_at: now + TRANSIENT_UNDO_TTL,
        }
    }

    pub fn is_expired(&self, now: Instant) -> bool {
        now >= self.expires_at
    }

    pub fn remaining_secs(&self, now: Instant) -> u64 {
        if now >= self.expires_at {
            0
        } else {
            self.expires_at.duration_since(now).as_secs().max(1)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
    TransientUndo,
    PersistentRollback,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub kind: ToastKind,
    pub message: String,
    pub action_hint: Option<String>,
    pub expires_at: Option<Instant>,
}

#[derive(Debug, Clone, Default)]
pub struct PersistentRollbackState {
    pub instance: Option<String>,
    pub revisions: Vec<ConfigRevisionInfo>,
    pub loading: bool,
    pub picker_open: bool,
    pub selected: usize,
    pub error: Option<String>,
    pub last_saved_label: Option<String>,
}

impl PersistentRollbackState {
    pub fn set_revisions(&mut self, instance: String, revisions: Vec<ConfigRevisionInfo>) {
        self.instance = Some(instance);
        self.revisions = revisions;
        self.loading = false;
        self.error = None;
        self.selected = self
            .selected
            .min(self.revisions.len().saturating_sub(1));
    }

    pub fn selected_revision(&self) -> Option<&ConfigRevisionInfo> {
        self.revisions.get(self.selected)
    }

    /// Returns the newest prior revision suitable for quick `Ctrl-Z` rollback.
    pub fn latest_rollback_target(&self) -> Option<u64> {
        if self.revisions.len() >= 2 {
            Some(self.revisions[1].revision)
        } else {
            self.revisions.first().map(|r| r.revision)
        }
    }
}

impl crate::client::state::Client {
    pub fn record_transient_undo(&mut self, label: impl Into<String>, inverse: InverseRuntimeOp) {
        let label = label.into();
        let entry = TransientUndo::new(label.clone(), inverse);
        let expires_at = entry.expires_at;
        self.transient_undo = Some(entry);
        self.toast = Some(Toast {
            kind: ToastKind::TransientUndo,
            message: label,
            action_hint: Some("[u] 撤销切换 (8s)".into()),
            expires_at: Some(expires_at),
        });
    }

    pub fn set_persistent_rollback_toast(&mut self, label: impl Into<String>) {
        let label = label.into();
        self.persistent_rollback.last_saved_label = Some(label.clone());
        self.toast = Some(Toast {
            kind: ToastKind::PersistentRollback,
            message: label,
            action_hint: Some("[Ctrl-Z] 回滚配置".into()),
            expires_at: Some(Instant::now() + Duration::from_secs(12)),
        });
    }

    pub fn expire_transient_undo(&mut self) -> bool {
        let now = Instant::now();
        let mut changed = false;
        if self
            .transient_undo
            .as_ref()
            .is_some_and(|undo| undo.is_expired(now))
        {
            self.transient_undo = None;
            changed = true;
        }
        if self
            .toast
            .as_ref()
            .is_some_and(|toast| toast.expires_at.is_some_and(|at| now >= at))
        {
            self.toast = None;
            changed = true;
        }
        changed
    }

    pub fn transient_undo_remaining_secs(&self) -> Option<u64> {
        let now = Instant::now();
        self.transient_undo
            .as_ref()
            .filter(|undo| !undo.is_expired(now))
            .map(|undo| undo.remaining_secs(now))
    }

    pub fn trigger_transient_undo(&mut self) -> crate::client::state::Input {
        let now = Instant::now();
        let Some(entry) = self.transient_undo.take() else {
            self.message = "没有可撤销的近期运行时切换".into();
            return crate::client::state::Input::Idle;
        };
        if entry.is_expired(now) {
            self.toast = None;
            self.message = "撤销窗口 (8s) 已过期".into();
            return crate::client::state::Input::Idle;
        }
        let instance = entry.inverse.instance().to_owned();
        let command = entry.inverse.into_command();
        let expected_pid = self
            .rows
            .iter()
            .find(|r| r.instance.name == instance)
            .and_then(|r| r.pid);
        self.toast = Some(Toast {
            kind: ToastKind::Success,
            message: format!("已撤销: {}", entry.label),
            action_hint: None,
            expires_at: Some(now + Duration::from_secs(4)),
        });
        crate::client::state::Input::Run(
            crate::client::protocol::Action::Runtime {
                name: instance,
                command,
                expected_pid,
            },
            None,
        )
    }

    pub fn open_history_picker(&mut self) -> crate::client::state::Input {
        let Some(name) = self.active_core().map(|r| r.instance.name.clone()) else {
            self.message = "当前没有激活配置档".into();
            return crate::client::state::Input::Idle;
        };
        self.persistent_rollback.picker_open = true;
        self.persistent_rollback.loading = true;
        self.persistent_rollback.error = None;
        crate::client::state::Input::Run(
            crate::client::protocol::Action::ConfigHistory(name),
            None,
        )
    }

    pub fn ctrl_z_rollback(&mut self) -> crate::client::state::Input {
        let Some(name) = self.active_core().map(|r| r.instance.name.clone()) else {
            return crate::client::state::Input::Idle;
        };
        if self.persistent_rollback.instance.as_deref() == Some(name.as_str()) {
            if let Some(revision) = self.persistent_rollback.latest_rollback_target() {
                return crate::client::state::Input::Run(
                    crate::client::protocol::Action::Rollback { name, revision },
                    None,
                );
            }
        }
        self.persistent_rollback.picker_open = true;
        self.persistent_rollback.loading = true;
        crate::client::state::Input::Run(
            crate::client::protocol::Action::ConfigHistory(name),
            None,
        )
    }
}

