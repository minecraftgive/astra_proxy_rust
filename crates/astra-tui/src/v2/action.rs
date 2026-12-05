//! Commands, backend events, workspace tabs, and key outcome contracts for Astra TUI v2.
use crate::v2::i18n::{tr, Lang};
use astra_ipc::management::v2::{
    BundleFileWrite, InstanceDetails, MonitorSnapshot, NetworkBatchRequest,
    NetworkDiagnosticsRequest, NetworkReport, NodeSourceInfo, ProgramInfo, StoragePaths,
};
use astra_model::{
    control::RouteExplanation,
    diagnostics::Report as GroupDiagnosticsReport,
    logging::LogLevel,
    network_state::Snapshot as NetworkStateSnapshot,
    runtime::{Mode, RuntimeView},
    CoreKind, RouteRequest, SubscriptionNodes,
};
use std::{
    collections::{BTreeMap, HashMap},
    net::IpAddr,
    path::PathBuf,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WorkspaceTab {
    #[default]
    Control,
    Traffic,
    Routing,
    Profiles,
    Logs,
    Settings,
}

impl WorkspaceTab {
    pub const ALL: [Self; 6] = [
        Self::Control,
        Self::Traffic,
        Self::Routing,
        Self::Profiles,
        Self::Logs,
        Self::Settings,
    ];

    pub fn index(self) -> usize {
        match self {
            Self::Control => 0,
            Self::Traffic => 1,
            Self::Routing => 2,
            Self::Profiles => 3,
            Self::Logs => 4,
            Self::Settings => 5,
        }
    }

    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    pub fn from_digit(c: char) -> Option<Self> {
        match c {
            '1' => Some(Self::Control),
            '2' => Some(Self::Traffic),
            '3' => Some(Self::Routing),
            '4' => Some(Self::Profiles),
            '5' => Some(Self::Logs),
            '6' => Some(Self::Settings),
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    pub fn from_launch_view(view: crate::windows::View) -> Self {
        use crate::windows::View;
        match view {
            View::Dashboard | View::Proxies => Self::Control,
            View::Connections | View::Dns => Self::Traffic,
            View::Rules | View::Diagnostics => Self::Routing,
            View::Nodes | View::Profiles => Self::Profiles,
            View::Settings => Self::Settings,
            View::Logs | View::TuiLog => Self::Logs,
        }
    }

    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            Self::Control => tr(lang, "控制", "Control"),
            Self::Traffic => tr(lang, "流量", "Traffic"),
            Self::Routing => tr(lang, "路由", "Routing"),
            Self::Profiles => tr(lang, "配置", "Profiles"),
            Self::Logs => tr(lang, "日志", "Logs"),
            Self::Settings => tr(lang, "设置", "Settings"),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SystemInfoSnapshot {
    pub storage_paths: Option<StoragePaths>,
    pub manager_info: Option<ProgramInfo>,
    pub local_info: Option<ProgramInfo>,
    pub terminals: Vec<crate::client::terminals::Candidate>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DocKind {
    Core,
    Routing,
    Nodes(Option<PathBuf>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyOutcome {
    Handled,
    Ignored,
    Quit,
    OpenExternalEditor {
        path: PathBuf,
        instance: String,
        kind: DocKind,
        draft_text: Option<String>,
        original: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedDoc {
    pub instance: String,
    pub kind: DocKind,
    pub path: PathBuf,
    pub text: String,
    pub original: String,
    pub revision: String,
    pub writable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElevationOffer {
    pub instance: String,
    pub socket: PathBuf,
    pub ticket: String,
    pub binary: PathBuf,
    pub sudo: PathBuf,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExitProbeResult {
    pub instance: String,
    pub outbound: String,
    pub connect_ms: Option<u64>,
    pub elapsed_ms: u64,
    pub ip: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogSessionEntry {
    pub id: String,
    pub started_ms: String,
    pub size: String,
    pub current: bool,
}

#[derive(Clone, Debug)]
pub enum UiCommand {
    Refresh,
    SelectInstance(String),
    CreateInstance {
        name: String,
        kind: CoreKind,
    },
    AddInstance {
        name: String,
        kind: CoreKind,
        config: PathBuf,
    },
    RemoveInstance {
        instance: String,
    },
    StartInstance {
        instance: String,
    },
    ForceStartInstance {
        instance: String,
    },
    StopInstance {
        instance: String,
    },
    RestartInstance {
        instance: String,
    },
    ReloadInstance {
        instance: String,
    },
    ValidateInstance {
        instance: String,
    },
    CloneConfig {
        instance: String,
        destination: PathBuf,
    },
    SetConfigPath {
        instance: String,
        path: PathBuf,
    },
    ShutdownAll,

    SetMode {
        instance: String,
        mode: Mode,
    },
    SetSystemProxy {
        instance: String,
        enabled: bool,
    },
    SetTun {
        instance: String,
        enabled: bool,
    },
    SetAllowLan {
        instance: String,
        enabled: bool,
    },
    SelectMember {
        instance: String,
        group: String,
        member: String,
    },
    TestGroup {
        instance: String,
        group: String,
    },
    SetChain {
        instance: String,
        group: String,
        members: Option<Vec<String>>,
    },
    Disconnect {
        instance: String,
        boot_id: Option<String>,
        id: Option<u64>,
    },
    ExplainRoute {
        instance: String,
        request: RouteRequest,
    },
    FakeIpLookup {
        instance: String,
        addresses: Vec<IpAddr>,
    },
    SetLogLevel {
        instance: String,
        level: LogLevel,
    },
    UpdateSubscriptions {
        instance: String,
    },
    ExitProbe {
        instance: String,
        outbound: String,
        ip: bool,
    },
    GroupDiagnostics {
        instance: String,
        targets: Option<Vec<String>>,
    },
    NetworkDiagnostics {
        instance: String,
        request: NetworkDiagnosticsRequest,
    },
    NetworkDiagnosticsBatch {
        instance: String,
        request: NetworkBatchRequest,
    },
    CancelTask {
        operation_id: String,
    },
    QueryNetworkState,
    FetchMonitor {
        instance: String,
    },

    LoadCoreDoc {
        instance: String,
    },
    LoadRoutingDoc {
        instance: String,
    },
    LoadNodeSources {
        instance: String,
    },
    LoadNodesDoc {
        instance: String,
        path: Option<PathBuf>,
    },
    LoadNodeTags {
        instance: String,
    },
    LoadSubscriptionNodes {
        instance: String,
    },
    SaveConfig {
        instance: String,
        original: String,
        text: String,
    },
    SaveRouting {
        instance: String,
        original: String,
        text: String,
    },
    SaveNodes {
        instance: String,
        path: Option<PathBuf>,
        original: Option<String>,
        text: String,
    },
    SaveBundle {
        instance: String,
        files: Vec<BundleFileWrite>,
    },
    ImportConfig {
        instance: String,
        input: String,
    },
    ImportNodes {
        instance: String,
        path: Option<PathBuf>,
        input: String,
        replace: bool,
    },
    SplitInlineNodes {
        instance: String,
    },

    LoadLogSessions {
        source: String,
    },
    TailLogs {
        source: String,
        session_id: Option<String>,
        reset: bool,
    },
    ToggleTuiLog(bool),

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

    CopyToClipboard {
        label: String,
        text: String,
    },

    LoadSystemInfo,
    SaveUiPreferences {
        language: crate::client::preferences::LanguageChoice,
        terminal: String,
    },
}

#[derive(Clone, Debug)]
pub enum BackendEvent {
    InstancesUpdated {
        rows: Vec<crate::client::protocol::Row>,
        details: HashMap<String, InstanceDetails>,
    },
    ManagerOffline {
        error: String,
    },
    RuntimeUpdated {
        instance: String,
        view: Box<RuntimeView>,
    },
    CoreOffline {
        instance: String,
        reason: Option<String>,
    },
    MonitorUpdated {
        instance: String,
        snapshot: Box<MonitorSnapshot>,
    },
    NetworkStateUpdated(Box<NetworkStateSnapshot>),
    ExitProbeFinished(ExitProbeResult),
    RouteExplained(Box<RouteExplanation>),
    RouteExplainedScoped {
        instance: String,
        boot_id: Option<String>,
        seq: u64,
        explanation: Box<RouteExplanation>,
    },
    FakeIpResolved(Box<crate::client::core_link::FakeIpLookupReply>),
    FakeIpResolvedScoped {
        instance: String,
        boot_id: Option<String>,
        seq: u64,
        reply: Box<crate::client::core_link::FakeIpLookupReply>,
    },
    CoreDocLoaded {
        instance: String,
        doc: Result<LoadedDoc, String>,
    },
    RoutingDocLoaded {
        instance: String,
        doc: Result<LoadedDoc, String>,
    },
    NodeSourcesLoaded {
        instance: String,
        sources: Result<Vec<NodeSourceInfo>, String>,
    },
    NodesDocLoaded {
        instance: String,
        doc: Result<LoadedDoc, String>,
    },
    NodeTagsLoaded {
        instance: String,
        tags: Vec<String>,
    },
    SubscriptionNodesLoaded {
        instance: String,
        nodes: BTreeMap<String, SubscriptionNodes>,
    },
    SaveCompleted {
        instance: String,
        kind: DocKind,
        ok: bool,
        message: String,
    },
    DiagStarted {
        operation_id: String,
        label: String,
    },
    DiagReportUpdated(Box<NetworkReport>),
    DiagFailed {
        operation_id: String,
        message: String,
    },
    GroupDiagnosticsFinished {
        instance: String,
        report: Box<GroupDiagnosticsReport>,
    },
    LogLevelUpdated {
        instance: String,
        level: LogLevel,
    },
    LogSessionsLoaded {
        source: String,
        sessions: Vec<LogSessionEntry>,
    },
    LogsAppended {
        source: String,
        lines: Vec<String>,
        reset: bool,
    },
    TuiLogUpdated {
        lines: Vec<String>,
    },
    StaleSessionPrompt {
        instance: String,
        message: String,
    },
    ElevationRequired {
        instance: String,
        message: String,
        expected_pid: Option<u32>,
    },
    ElevationOfferReady(ElevationOffer),
    ConfigRegenerated {
        instance: String,
        message: String,
    },
    Busy(Option<String>),
    Toast {
        ok: bool,
        message: String,
    },
    SystemInfoLoaded(Box<SystemInfoSnapshot>),
    PreferencesLoaded {
        path: PathBuf,
        preferences: crate::client::preferences::Preferences,
        error: Option<String>,
    },
    PreferencesSaveFailed {
        path: PathBuf,
        error: String,
    },
}
