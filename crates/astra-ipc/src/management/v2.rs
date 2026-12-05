//! Typed management v8. All counters and revisions crossing JSON are native u64 integers.
pub use astra_model::{config::routing::RuleSpec, logging::LogLevel, SubscriptionNodes};
pub use astra_platform::program_info::ProgramInfo;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

mod network;
pub use network::*;
mod core_network;
pub use core_network::*;

pub const VERSION: u16 = 8;
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub version: u16,
    pub id: String,
    pub body: RequestBody,
}
impl Request {
    pub fn new(id: impl Into<String>, body: RequestBody) -> Self {
        Self {
            version: VERSION,
            id: id.into(),
            body,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RequestBody {
    Local(LocalCommand),
    Query(Query),
    Execute {
        operation_id: String,
        command: Command,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Query {
    NetworkCore {
        instance: String,
    },
    Hello,
    ProgramInfo,
    /// Read-only OS snapshot from the target Agent, never the frontend host.
    NetworkState,
    Instances,
    Document {
        instance: String,
    },
    RoutingDocument {
        instance: String,
    },
    NodeSources {
        instance: String,
    },
    NodesDocument {
        instance: String,
        #[serde(default)]
        path: Option<PathBuf>,
    },
    NodeTags {
        instance: String,
    },
    SubscriptionNodes {
        instance: String,
    },
    DiagnosticTargets {
        instance: String,
    },
    /// One header probe of `outbound`: TCP handshake time, plus the exit IP when `ip`.
    ExitProbe {
        instance: String,
        outbound: String,
        ip: bool,
        /// Keep the probe core loaded this long for the next round; none exits after answering.
        keep_alive_secs: Option<u32>,
    },
    LogLevel {
        instance: String,
    },
    StoragePaths,
    Task {
        operation_id: String,
    },
    NetworkReport {
        operation_id: String,
        cursor: Option<u64>,
    },
    Events {
        cursor: u64,
        wait_ms: u64,
    },
    InspectProfile {
        instance: String,
    },
    PreviewImport {
        source: ImportSource,
    },
    ConfigHistory {
        instance: String,
    },
    Health {
        instance: String,
    },
    DualExitProbe {
        instance: String,
        #[serde(default)]
        force_refresh: bool,
    },
    LogChunk {
        source: String,
        #[serde(default)]
        session: Option<String>,
        #[serde(default)]
        cursor: Option<LogCursor>,
        #[serde(default)]
        limit_bytes: Option<usize>,
        #[serde(default)]
        filter: Option<String>,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Command {
    CancelTask {
        operation_id: String,
    },
    Create {
        name: String,
    },
    Add {
        name: String,
        config: PathBuf,
    },
    Remove {
        instance: String,
    },
    Start {
        instance: String,
    },
    /// Start without interactive elevation; fails if any dependency needs it.
    StartSilent {
        instance: String,
    },
    /// Discard old session metadata after explicit user confirmation.
    ForceStart {
        instance: String,
    },
    Stop {
        instance: String,
    },
    Restart {
        instance: String,
    },
    Reload {
        instance: String,
    },
    Validate {
        instance: String,
    },
    UpdateSubscriptions {
        instance: String,
    },
    Diagnostics {
        instance: String,
        targets: Option<Vec<String>>,
    },
    SetLogLevel {
        instance: String,
        level: LogLevel,
    },
    CloneConfig {
        instance: String,
        destination: PathBuf,
    },
    SetConfig {
        instance: String,
        path: PathBuf,
    },
    SaveRouting {
        instance: String,
        original: String,
        text: String,
    },
    SaveNodes {
        instance: String,
        #[serde(default)]
        path: Option<PathBuf>,
        #[serde(default)]
        original: Option<String>,
        text: String,
    },
    SaveBundle {
        instance: String,
        files: Vec<BundleFileWrite>,
    },
    SaveConfig {
        instance: String,
        original: String,
        text: String,
    },
    /// Accepted asynchronously; query NetworkReport for progress and the outcome.
    NetworkDiagnostics {
        instance: String,
        request: NetworkDiagnosticsRequest,
    },
    NetworkDiagnosticsBatch {
        instance: String,
        request: NetworkBatchRequest,
    },
    Shutdown,
    Connect {
        instance: String,
        #[serde(default)]
        takeover: Option<InboundTakeover>,
        #[serde(default)]
        force: bool,
    },
    Disconnect {
        instance: String,
    },
    ActivateProfile {
        instance: String,
        #[serde(default)]
        force: bool,
    },
    SetAutoStart {
        instance: String,
        enabled: bool,
    },
    Import {
        instance: String,
        source: ImportSource,
        #[serde(default)]
        activate: bool,
    },
    AddRule {
        instance: String,
        rule: RuleSpec,
        #[serde(default)]
        position: Option<usize>,
    },
    MoveRule {
        instance: String,
        from_index: usize,
        to_index: usize,
    },
    UpdateRule {
        instance: String,
        index: usize,
        rule: RuleSpec,
    },
    DeleteRule {
        instance: String,
        index: usize,
    },
    DryRunSave {
        instance: String,
        files: Vec<BundleFileWrite>,
    },
    Rollback {
        instance: String,
        revision: u64,
    },
    ApplyFix {
        instance: String,
        fix_id: String,
    },
    ClearLatch,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkDiagnosticsRequest {
    pub egress: astra_model::nettool::Egress,
    pub probe: astra_model::nettool::Probe,
    pub count: u32,
    pub interval_ms: u64,
    pub timeout_ms: u64,
    #[serde(default)]
    pub resolver: Option<String>,
    #[serde(default)]
    pub family: Option<astra_model::nettool::AddressFamily>,
}
impl NetworkDiagnosticsRequest {
    pub fn into_core(self) -> anyhow::Result<astra_model::nettool::DetailedRequest> {
        Ok(astra_model::nettool::DetailedRequest {
            request: astra_model::nettool::Request {
                config: String::new(),
                egress: self.egress,
                probe: self.probe,
                count: self.count,
                interval_ms: self.interval_ms,
                timeout_ms: self.timeout_ms,
            },
            pinned: None,
            resolver: self.resolver,
            family: self.family,
            path_context: None,
            interface_resolvers: Vec::new(),
        })
    }
}
impl From<astra_model::nettool::Request> for NetworkDiagnosticsRequest {
    fn from(value: astra_model::nettool::Request) -> Self {
        Self {
            egress: value.egress,
            probe: value.probe,
            count: value.count,
            interval_ms: value.interval_ms,
            timeout_ms: value.timeout_ms,
            resolver: None,
            family: None,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub version: u16,
    pub id: String,
    pub result: Result<ResponseBody, ApiError>,
}
impl Response {
    pub fn success(id: String, value: ResponseBody) -> Self {
        Self {
            version: VERSION,
            id,
            result: Ok(value),
        }
    }
    pub fn error(id: String, code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            version: VERSION,
            id,
            result: Err(ApiError {
                code,
                message: message.into(),
                details: None,
                remedy: None,
            }),
        }
    }
    pub fn error_with_remedy(
        id: String,
        code: ErrorCode,
        message: impl Into<String>,
        remedy: Remedy,
    ) -> Self {
        Self {
            version: VERSION,
            id,
            result: Err(ApiError {
                code,
                message: message.into(),
                details: None,
                remedy: Some(remedy),
            }),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    VersionMismatch,
    InvalidRequest,
    NotFound,
    Conflict,
    OutcomeUnknown,
    Unsupported,
    RequiresLocalAction,
    Internal,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Remedy {
    ReallocatePort {
        instance: String,
        listener: String,
        occupied_port: u16,
        suggested_port: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        occupant_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        occupant_pid: Option<u32>,
    },
    ElevateTun {
        instance: String,
    },
    ForceTakeover {
        instance: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stale_pid: Option<u32>,
    },
    ClearDiagnosticLatch,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<SaveOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remedy: Option<Remedy>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ResponseBody {
    NetworkCore(NetworkCoreReply),
    Local(serde_json::Value),
    Cancellation(Cancellation),
    Hello(Hello),
    ProgramInfo(ProgramInfo),
    Instances(Vec<Instance>),
    Document(Document),
    NodeSources(Vec<NodeSourceInfo>),
    NodesDocument(NodesDocument),
    SaveOutcome(SaveOutcome),
    StartOutcome(StartOutcome),
    NodeTags(Vec<String>),
    SubscriptionNodes(BTreeMap<String, SubscriptionNodes>),
    DiagnosticTargets(serde_json::Value),
    Diagnostics(serde_json::Value),
    ExitProbe(serde_json::Value),
    NetworkReport(NetworkReport),
    NetworkState(astra_model::network_state::Snapshot),
    LogLevel(LogLevel),
    StoragePaths(StoragePaths),
    Task(Task),
    Done {
        message: String,
    },
    Events(EventBatch),
    ProfileInspection(ProfileInspection),
    ImportPreview(ImportPreview),
    ImportOutcome(ImportOutcome),
    ConfigHistory(Vec<ConfigRevisionInfo>),
    Health(HealthReport),
    DualExitProbe(DualExitStatus),
    LogChunk(LogChunkReply),
    DryRunOutcome(DryRunOutcome),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InboundTakeover {
    pub system_proxy: bool,
    pub tun: bool,
    pub allow_lan: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileInspection {
    pub instance: String,
    pub config_path: PathBuf,
    pub valid: bool,
    pub validation_error: Option<String>,
    pub config_bytes: usize,
    pub limit_bytes: usize,
    pub listeners: Vec<String>,
    pub ports: Vec<u16>,
    pub handoff_ports: Vec<u16>,
    pub port_conflicts: Vec<PortConflict>,
    pub requires_elevation: bool,
    pub inbound_takeover: InboundTakeover,
    pub group_count: usize,
    pub node_count: usize,
    pub rule_count: usize,
    pub auto_start: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortConflict {
    pub port: u16,
    pub listener: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occupant_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occupant_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ImportSource {
    SubscriptionUrl { url: String },
    File { path: PathBuf },
    Text { text: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImportPreview {
    pub valid_count: usize,
    pub invalid_count: usize,
    pub regions: BTreeMap<String, usize>,
    pub sample_tags: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportOutcome {
    pub instance: String,
    pub valid_count: usize,
    pub invalid_count: usize,
    pub path: PathBuf,
    pub revision: String,
    pub activated: bool,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigRevisionInfo {
    pub revision: u64,
    pub created_at_ms: u64,
    pub summary: String,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthSeverity {
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthCheckItem {
    pub id: String,
    pub title: String,
    pub severity: HealthSeverity,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_diff: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HealthReport {
    pub instance: String,
    pub sampled_at_ms: u64,
    pub incomplete: bool,
    pub items: Vec<HealthCheckItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExitEndpointInfo {
    pub ip: Option<String>,
    pub country: Option<String>,
    pub city: Option<String>,
    pub region: Option<String>,
    pub latency_ms: Option<u64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DualExitStatus {
    pub instance: String,
    pub probing: bool,
    pub sampled_at_ms: u64,
    pub direct: Option<ExitEndpointInfo>,
    pub proxy: Option<ExitEndpointInfo>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogCursor {
    pub device: u64,
    pub inode: u64,
    pub offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogSessionInfo {
    pub id: String,
    pub started_ms: u64,
    pub size: u64,
    pub current: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogChunkReply {
    pub waiting: bool,
    pub text: String,
    pub cursor: Option<LogCursor>,
    pub reset: bool,
    pub skip_prefix: bool,
    pub more: bool,
    pub sessions: Vec<LogSessionInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectKind {
    Applied,
    NextStart,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub scope: FileScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    pub bytes: usize,
    pub diff: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DryRunOutcome {
    pub valid: bool,
    pub effect: EffectKind,
    pub total_bytes: usize,
    pub message: String,
    pub errors: Vec<String>,
    pub diffs: Vec<FileDiff>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", content = "data", rename_all = "snake_case")]
pub enum StartOutcome {
    Started { message: String },
    ConfigRegenerated(Document),
    StaleSession { message: String },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub version: u16,
    pub role: String,
    pub epoch: String,
    pub build_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum LocalCommand {
    PrepareElevation {
        instance: String,
        expected_pid: Option<u32>,
    },
    WaitElevation {
        instance: String,
        ticket: String,
    },
    CancelElevation {
        instance: String,
        ticket: String,
    },
    EnableTun {
        instance: String,
        expected_pid: Option<u32>,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", content = "message", rename_all = "snake_case")]
pub enum Cancellation {
    AlreadyFinished(String),
    UnsafeToCancel(String),
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instance {
    pub id: String,
    pub name: String,
    pub config: PathBuf,
    pub pid: Option<u32>,
    pub state: String,
    pub uptime_secs: u64,
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub changed: bool,
    #[serde(default)]
    pub details: Option<InstanceDetails>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InstanceDetails {
    /// Explicit opt-in from this instance's top-level TOML configuration.
    pub auto_start: bool,
    pub network_recovery: Option<astra_model::recovery::Notice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbound_takeover: Option<InboundTakeover>,
    pub modes: Vec<String>,
    pub listeners: Vec<String>,
    pub outbounds: Vec<String>,
    pub outbound_count: usize,
    pub rules: usize,
    pub log_level: LogLevel,
    pub config_unavailable: bool,
    pub diagnostics_supported: bool,
    pub node_tags_supported: bool,
    pub explanation_supported: bool,
    pub subscription_nodes_supported: bool,
    pub runtime_supported: bool,
    /// Enabling TUN needs the sudo hand-off on this platform and account.
    pub elevation_supported: bool,
    pub control_socket: Option<PathBuf>,
    pub boot_id: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoragePaths {
    pub config: PathBuf,
    pub state: PathBuf,
}
/// Process metrics cover only the managed PID, not child workers or the host OS.
/// Network counters cover instance relay traffic, not physical network adapters.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MonitorSnapshot {
    #[serde(default)]
    pub internal: Option<astra_model::monitor::InternalSnapshot>,
    pub sampled_at_ms: u64,
    pub instance: String,
    pub pid: Option<u32>,
    pub uptime_secs: u64,
    /// 100% means one logical CPU. None until a second process sample exists.
    pub cpu_percent: Option<f64>,
    pub memory_bytes: Option<u64>,
    pub virtual_memory_bytes: Option<u64>,
    pub upload_bytes: Option<u64>,
    pub download_bytes: Option<u64>,
    pub active_connections: Option<u32>,
    pub total_connections: Option<u64>,
    pub error: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    pub instance: String,
    pub path: PathBuf,
    pub text: String,
    pub revision: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeSourceKind {
    Companion,
    External,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSourceInfo {
    pub path: PathBuf,
    pub relative_or_name: String,
    pub kind: NodeSourceKind,
    pub exists: bool,
    pub writable: bool,
    pub outbound_count: usize,
    #[serde(default)]
    pub subscription_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodesDocument {
    pub instance: String,
    pub path: PathBuf,
    pub exists: bool,
    pub writable: bool,
    pub text: String,
    pub revision: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileScope {
    Config,
    Routing,
    Nodes,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleFileWrite {
    pub scope: FileScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
    pub text: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveState {
    Applied,
    NextStart,
    Rejected,
    Restored,
    RecoveryFailed,
    OutcomeUnknown,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveOutcome {
    pub state: SaveState,
    pub disk_saved: Option<bool>,
    pub runtime_applied: Option<bool>,
    pub recovery: Option<String>,
    pub operation_id: String,
    pub message: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Running,
    Complete,
    Failed,
    OutcomeUnknown,
    NeedsRecovery,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: String,
    pub state: TaskState,
    pub message: String,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub sequence: u64,
    pub operation_id: Option<String>,
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<EventPayload>,
    pub timestamp_ms: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum EventPayload {
    Diagnostics(serde_json::Value),
    ProfileState {
        instance: String,
        state: String,
    },
    TaskProgress {
        operation_id: String,
        message: String,
    },
    HealthChanged {
        instance: String,
    },
    DualExit(DualExitStatus),
    SubscriptionSynced {
        instance: String,
        count: usize,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventBatch {
    pub events: Vec<Event>,
    pub cursor: u64,
    pub resync_required: bool,
}

#[cfg(test)]
#[path = "test/network_request_test.rs"]
mod network_request_tests;

#[cfg(test)]
#[path = "test/save_config_test.rs"]
mod save_config_tests;
