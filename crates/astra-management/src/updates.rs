//! Versioned JSON carried inside the existing management Reply, never bincode fields.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UpdateIntent {
    Stage { package: PathBuf },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateRequest {
    pub operation_id: String,
    pub intent: UpdateIntent,
}
impl UpdateRequest {
    pub fn new(intent: UpdateIntent) -> Self {
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            operation_id: format!(
                "{}-{}-{}",
                std::process::id(),
                astra_ipc::progress::now_ms(),
                SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ),
            intent,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    #[default]
    Validating,
    Staged,
    Failed,
}
impl UpdatePhase {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Staged | Self::Failed)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Validating => "Validating package",
            Self::Staged => "Staged; running version unchanged",
            Self::Failed => "Not applied",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateOperation {
    pub request: UpdateRequest,
    pub phase: UpdatePhase,
    pub target_directory: Option<PathBuf>,
    pub release_id: Option<String>,
    pub pending_record_saved: bool,
    pub error: Option<String>,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateCapabilities {
    pub operation_running: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateStatus {
    pub schema_version: u16,
    pub host_version: String,
    pub manager_binary: Option<PathBuf>,
    pub runtime_directory: PathBuf,
    pub next_launch: Option<astra_model::update::CurrentRelease>,
    pub staged_release_id: Option<String>,
    pub capabilities: UpdateCapabilities,
    pub operation: Option<UpdateOperation>,
    pub observed_at_ms: u64,
}
impl Default for UpdateStatus {
    fn default() -> Self {
        Self {
            schema_version: 1,
            host_version: env!("CARGO_PKG_VERSION").into(),
            manager_binary: std::env::current_exe().ok(),
            runtime_directory: Default::default(),
            next_launch: None,
            staged_release_id: None,
            capabilities: Default::default(),
            operation: None,
            observed_at_ms: 0,
        }
    }
}
