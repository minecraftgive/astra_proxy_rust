//! Typed management v8 client transport and lightweight frontend UI actions.
use anyhow::Result;
pub use crate::client::logs::{LogChunk, LogCursor, LogSession};
pub use astra_ipc::management::v2::{
    self, ApiError, BundleFileWrite, ConfigRevisionInfo, DryRunOutcome, DualExitStatus,
    EventBatch, EventPayload, FileScope, HealthReport, ImportOutcome, ImportPreview, ImportSource,
    InboundTakeover, InstanceDetails, LogLevel, NodeSourceInfo, NodeSourceKind, NodesDocument,
    ProfileInspection, Remedy, RuleSpec, StoragePaths, SubscriptionNodes,
};
use astra_ipc::management::v2 as v;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex, OnceLock,
    },
    time::Duration,
};

#[derive(Debug, Clone)]
pub struct ApiFailure(pub v::ApiError);

impl std::fmt::Display for ApiFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.0.code, self.0.message)
    }
}

impl std::error::Error for ApiFailure {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instance {
    pub name: String,
    pub config: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub instance: Instance,
    pub pid: Option<u32>,
    pub state: String,
    pub uptime: u64,
    pub changed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RowsSnapshot {
    pub rows: Vec<Row>,
    pub details: Option<HashMap<String, InstanceDetails>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Action {
    List,
    Add(Instance),
    Create {
        name: String,
    },
    Remove(String),
    Start(String),
    StartSilent(String),
    ForceStart(String),
    Stop(String),
    Connect {
        name: String,
        takeover: Option<InboundTakeover>,
        force: bool,
    },
    Disconnect(String),
    ActivateProfile {
        name: String,
        force: bool,
    },
    SetAutoStart {
        name: String,
        enabled: bool,
    },
    InspectProfile(String),
    PreviewImport(ImportSource),
    ImportSource {
        name: String,
        source: ImportSource,
        activate: bool,
    },
    AddRule {
        name: String,
        rule: RuleSpec,
        position: Option<usize>,
    },
    MoveRule {
        name: String,
        from_index: usize,
        to_index: usize,
    },
    UpdateRule {
        name: String,
        index: usize,
        rule: RuleSpec,
    },
    DeleteRule {
        name: String,
        index: usize,
    },
    DryRunSave {
        name: String,
        files: Vec<BundleFileWrite>,
    },
    ConfigHistory(String),
    Rollback {
        name: String,
        revision: u64,
    },
    Health(String),
    ApplyFix {
        name: String,
        fix_id: String,
    },
    DualExitProbe {
        name: String,
        force_refresh: bool,
    },
    ClearLatch,
    ReallocatePortAndConnect {
        name: String,
        listener: String,
        port: u16,
    },
    Restart(String),
    Reload(String),
    SetConfig(String, PathBuf),
    Read(String),
    ReadNodes {
        name: String,
        path: Option<PathBuf>,
    },
    ReadRouting(String),
    Save {
        name: String,
        original: String,
        text: String,
    },
    SaveNodes {
        name: String,
        path: Option<PathBuf>,
        original: Option<String>,
        text: String,
    },
    SaveRouting {
        name: String,
        original: String,
        text: String,
    },
    SaveBundle {
        name: String,
        files: Vec<BundleFileWrite>,
    },
    SplitInlineNodes {
        name: String,
        original: String,
        text: String,
    },
    AttachNodeFile {
        name: String,
        entry: String,
    },
    AddSubscriptionNodeFile {
        name: String,
        sub_name: String,
        url: String,
    },
    MigrateSubscriptions {
        name: String,
        original: String,
        text: String,
    },
    DetachNodeFile {
        name: String,
        path: PathBuf,
    },
    ImportBundle {
        name: String,
        core_original: String,
        core_toml: String,
        nodes_toml: Option<String>,
        routing_toml: Option<String>,
    },
    CloneConfig(String, PathBuf),
    Validate(String),
    Logs(String),
    Shutdown,
    SetLogLevel {
        name: String,
        level: LogLevel,
    },
    Diagnostics(String),
    ExplainRoute {
        name: String,
        request: astra_model::RouteRequest,
    },
    InspectConnection {
        name: String,
        connection_id: u64,
    },
    TestGroupProgress {
        name: String,
        group: String,
        expected_pid: Option<u32>,
    },
    UpdateSubscriptions(String),
    Runtime {
        name: String,
        command: astra_model::runtime::Command,
        expected_pid: Option<u32>,
    },
    PrepareElevation {
        name: String,
        expected_pid: Option<u32>,
    },
    WaitElevation {
        name: String,
        ticket: String,
    },
    CancelElevation {
        name: String,
        ticket: String,
    },
}

impl Action {
    pub fn summary(&self) -> &'static str {
        match self {
            Self::List => "Refresh instances",
            Self::Add(_) => "Add profile",
            Self::Create { .. } => "Create profile",
            Self::Remove(_) => "Remove profile",
            Self::Start(_) | Self::StartSilent(_) | Self::Connect { .. } => "Connect",
            Self::ForceStart(_) => "Force start",
            Self::Stop(_) | Self::Disconnect(_) => "Disconnect",
            Self::ActivateProfile { .. } => "Activate profile",
            Self::SetAutoStart { .. } => "Set auto-start",
            Self::InspectProfile(_) => "Inspect profile",
            Self::PreviewImport(_) => "Preview import",
            Self::ImportSource { .. } => "Import nodes",
            Self::AddRule { .. } => "Add routing rule",
            Self::MoveRule { .. } => "Move routing rule",
            Self::UpdateRule { .. } => "Update routing rule",
            Self::DeleteRule { .. } => "Delete routing rule",
            Self::DryRunSave { .. } => "Validate changes",
            Self::ConfigHistory(_) => "Config history",
            Self::Rollback { .. } => "Rollback config",
            Self::Health(_) => "Health check",
            Self::ApplyFix { .. } => "Apply fix",
            Self::DualExitProbe { .. } => "Dual exit probe",
            Self::ClearLatch => "Clear diagnostic latch",
            Self::ReallocatePortAndConnect { .. } => "Reallocate port and connect",
            Self::Restart(_) => "Restart",
            Self::Reload(_) => "Reload",
            Self::SetConfig(_, _) => "Config path",
            Self::Read(_) => "Read configuration",
            Self::ReadNodes { .. } => "Read nodes configuration",
            Self::ReadRouting(_) => "Read routing rules",
            Self::Save { .. } => "Save",
            Self::SaveNodes { .. } => "Save nodes configuration",
            Self::SaveRouting { .. } => "Save routing rules",
            Self::SaveBundle { .. } => "Save configuration bundle",
            Self::SplitInlineNodes { .. } => "Split inline outbounds",
            Self::AttachNodeFile { .. } => "Attach external node file",
            Self::AddSubscriptionNodeFile { .. } => "Add subscription node file",
            Self::MigrateSubscriptions { .. } => "Migrate subscriptions to node files",
            Self::DetachNodeFile { .. } => "Detach external node file",
            Self::ImportBundle { .. } => "Import profile bundle",
            Self::CloneConfig(_, _) => "Copy config",
            Self::Validate(_) => "Validate",
            Self::Logs(_) => "Logs",
            Self::Shutdown => "Stop all",
            Self::SetLogLevel { .. } => "Set log level",
            Self::Diagnostics(_) => "Connectivity / Exit IP",
            Self::ExplainRoute { .. } => "Route explanation",
            Self::InspectConnection { .. } => "Inspect connection",
            Self::TestGroupProgress { .. } => "Test proxy group",
            Self::UpdateSubscriptions(_) => "Update subscriptions",
            Self::Runtime { .. } => "Runtime change",
            Self::PrepareElevation { .. } => "Prepare TUN elevation",
            Self::WaitElevation { .. } => "Wait for elevated core",
            Self::CancelElevation { .. } => "Cancel TUN elevation",
        }
    }
}

static TARGET: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

pub fn configure(path: PathBuf) {
    *TARGET.get_or_init(Default::default).lock().unwrap() = Some(path);
}

pub fn target() -> Option<PathBuf> {
    TARGET.get_or_init(Default::default).lock().unwrap().clone()
}

pub fn is_local_target() -> bool {
    true
}

pub fn session_home(home: &Path) -> Result<PathBuf> {
    if let Some(endpoint) = target() {
        use sha2::Digest;
        let identity = format!("{}\0", endpoint.display());
        let key = format!("{:x}", sha2::Sha256::digest(identity.as_bytes()));
        let path = home.join("remote-sessions").join(key);
        astra_platform::storage::private_dir(&path)?;
        Ok(path)
    } else {
        Ok(home.into())
    }
}

pub fn id() -> String {
    static N: AtomicU64 = AtomicU64::new(1);
    format!(
        "tui-{}-{}-{}",
        std::process::id(),
        astra_ipc::progress::now_ms(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

pub fn rows_from_v2(items: Vec<v::Instance>) -> RowsSnapshot {
    let mut details = HashMap::with_capacity(items.len());
    let rows = items
        .into_iter()
        .map(|i| {
            details.insert(i.name.clone(), i.details.unwrap_or_default());
            Row {
                instance: Instance {
                    name: i.name,
                    config: i.config,
                },
                pid: i.pid,
                state: i.state,
                uptime: i.uptime_secs,
                changed: i.changed,
            }
        })
        .collect();
    RowsSnapshot {
        rows,
        details: Some(details),
    }
}

pub fn check_hello(hello: &v::Hello) -> Result<()> {
    anyhow::ensure!(
        hello.version == v::VERSION && hello.build_id == env!("CARGO_PKG_VERSION"),
        "Manager protocol or build mismatch (expected protocol v{}, build {}; got protocol v{}, build {}). Restart astra-manager to switch to the current manager.",
        v::VERSION,
        env!("CARGO_PKG_VERSION"),
        hello.version,
        hello.build_id,
    );
    Ok(())
}

async fn dispatch_request(endpoint: PathBuf, request: v::Request) -> Result<v::Response> {
    #[cfg(not(test))]
    {
        astra_ipc::management::v3::request_pooled(&endpoint, request).await
    }
    #[cfg(test)]
    {
        // Unit tests in astra-client spin up single-accept AMV2 mock listeners calling
        // `client::receive().unwrap()`. Production builds always route through AMV3 pooling.
        astra_ipc::management::ManagerClient::new(endpoint)
            .request_v2(request)
            .await
    }
}

pub async fn request(socket: &Path, body: v::RequestBody) -> Result<v::ResponseBody> {
    let endpoint = endpoint_for(socket);
    let request = v::Request::new(id(), body);
    dispatch_request(endpoint, request)
        .await?
        .result
        .map_err(|e| ApiFailure(e).into())
}

pub fn endpoint_for(socket: &Path) -> PathBuf {
    TARGET
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| {
            if socket.file_name().is_some_and(|n| n == "manager.sock") {
                socket.with_file_name("management.sock")
            } else {
                socket.into()
            }
        })
}

pub async fn request_with_timeout(
    socket: &Path,
    body: v::RequestBody,
    timeout: Duration,
) -> Result<v::ResponseBody> {
    let endpoint = endpoint_for(socket);
    let request = v::Request::new(id(), body);
    tokio::time::timeout(timeout, dispatch_request(endpoint, request))
        .await
        .map_err(|_| anyhow::anyhow!("management reply timed out"))??
        .result
        .map_err(|e| ApiFailure(e).into())
}

pub async fn query(p: &Path, q: v::Query) -> Result<v::ResponseBody> {
    request(p, v::RequestBody::Query(q)).await
}

pub async fn execute(p: &Path, c: v::Command) -> Result<v::ResponseBody> {
    execute_id(p, id(), c).await
}

pub fn execute_id(
    p: &Path,
    operation_id: String,
    c: v::Command,
) -> futures_util::future::BoxFuture<'_, Result<v::ResponseBody>> {
    Box::pin(async move {
        request(
            p,
            v::RequestBody::Execute {
                operation_id,
                command: c,
            },
        )
        .await
    })
}

pub async fn events(socket: &Path, cursor: u64, wait_ms: u64) -> Result<EventBatch> {
    let timeout = Duration::from_millis(wait_ms.saturating_add(5_000));
    match request_with_timeout(
        socket,
        v::RequestBody::Query(v::Query::Events { cursor, wait_ms }),
        timeout,
    )
    .await?
    {
        v::ResponseBody::Events(batch) => Ok(batch),
        other => anyhow::bail!("Expected events batch, received {other:?}"),
    }
}

pub async fn inspect_profile(socket: &Path, instance: String) -> Result<ProfileInspection> {
    match query(socket, v::Query::InspectProfile { instance }).await? {
        v::ResponseBody::ProfileInspection(report) => Ok(report),
        other => anyhow::bail!("Expected profile inspection, received {other:?}"),
    }
}

pub async fn preview_import(socket: &Path, source: ImportSource) -> Result<ImportPreview> {
    match query(socket, v::Query::PreviewImport { source }).await? {
        v::ResponseBody::ImportPreview(preview) => Ok(preview),
        other => anyhow::bail!("Expected import preview, received {other:?}"),
    }
}

pub async fn config_history(socket: &Path, instance: String) -> Result<Vec<ConfigRevisionInfo>> {
    match query(socket, v::Query::ConfigHistory { instance }).await? {
        v::ResponseBody::ConfigHistory(revisions) => Ok(revisions),
        other => anyhow::bail!("Expected config history, received {other:?}"),
    }
}

pub async fn health(socket: &Path, instance: String) -> Result<HealthReport> {
    match query(socket, v::Query::Health { instance }).await? {
        v::ResponseBody::Health(report) => Ok(report),
        other => anyhow::bail!("Expected health report, received {other:?}"),
    }
}

pub async fn dual_exit_probe(
    socket: &Path,
    instance: String,
    force_refresh: bool,
) -> Result<DualExitStatus> {
    match query(
        socket,
        v::Query::DualExitProbe {
            instance,
            force_refresh,
        },
    )
    .await?
    {
        v::ResponseBody::DualExitProbe(status) => Ok(status),
        other => anyhow::bail!("Expected dual exit probe, received {other:?}"),
    }
}

pub async fn log_chunk(
    socket: &Path,
    source: String,
    session: Option<String>,
    cursor: Option<v::LogCursor>,
    limit_bytes: Option<usize>,
    filter: Option<String>,
) -> Result<v::LogChunkReply> {
    match query(
        socket,
        v::Query::LogChunk {
            source,
            session,
            cursor,
            limit_bytes,
            filter,
        },
    )
    .await?
    {
        v::ResponseBody::LogChunk(reply) => Ok(reply),
        other => anyhow::bail!("Expected log chunk, received {other:?}"),
    }
}

pub async fn dry_run_save(
    socket: &Path,
    instance: String,
    files: Vec<BundleFileWrite>,
) -> Result<DryRunOutcome> {
    match execute(socket, v::Command::DryRunSave { instance, files }).await? {
        v::ResponseBody::DryRunOutcome(outcome) => Ok(outcome),
        other => anyhow::bail!("Expected dry-run outcome, received {other:?}"),
    }
}

pub async fn instances(socket: &Path) -> Result<RowsSnapshot> {
    match query(socket, v::Query::Instances).await? {
        v::ResponseBody::Instances(items) => Ok(rows_from_v2(items)),
        other => anyhow::bail!("Expected instances, received {other:?}"),
    }
}

pub async fn storage_paths(socket: &Path) -> Result<StoragePaths> {
    match query(socket, v::Query::StoragePaths).await? {
        v::ResponseBody::StoragePaths(paths) => Ok(paths),
        other => anyhow::bail!("Expected storage paths, received {other:?}"),
    }
}

/// One header exit probe through the manager's probe core for `instance`.
pub async fn exit_probe(
    p: &Path,
    instance: String,
    outbound: String,
    ip: bool,
    keep_alive: Option<Duration>,
) -> Result<astra_model::diagnostics::Probe> {
    let keep_alive_secs = keep_alive.map(|d| d.as_secs().min(u64::from(u32::MAX)) as u32);
    match query(
        p,
        v::Query::ExitProbe {
            instance,
            outbound,
            ip,
            keep_alive_secs,
        },
    )
    .await?
    {
        v::ResponseBody::ExitProbe(value) => Ok(serde_json::from_value(value)?),
        other => anyhow::bail!("Expected exit probe, received {other:?}"),
    }
}

pub async fn log_level(socket: &Path, name: &str) -> Result<LogLevel> {
    match query(
        socket,
        v::Query::LogLevel {
            instance: name.to_owned(),
        },
    )
    .await?
    {
        v::ResponseBody::LogLevel(level) => Ok(level),
        other => anyhow::bail!("Expected log level, received {other:?}"),
    }
}

pub async fn document(socket: &Path, instance: String) -> Result<String> {
    match query(socket, v::Query::Document { instance }).await? {
        v::ResponseBody::Document(doc) => Ok(doc.text),
        other => anyhow::bail!("Expected document, received {other:?}"),
    }
}

pub async fn routing_document(socket: &Path, instance: String) -> Result<String> {
    match query(socket, v::Query::RoutingDocument { instance }).await? {
        v::ResponseBody::Document(doc) => Ok(doc.text),
        other => anyhow::bail!("Expected routing document, received {other:?}"),
    }
}

pub async fn node_sources(socket: &Path, instance: String) -> Result<Vec<NodeSourceInfo>> {
    match query(socket, v::Query::NodeSources { instance }).await? {
        v::ResponseBody::NodeSources(sources) => Ok(sources),
        other => anyhow::bail!("Expected node sources, received {other:?}"),
    }
}

pub async fn nodes_document(
    socket: &Path,
    instance: String,
    path: Option<PathBuf>,
) -> Result<NodesDocument> {
    match query(socket, v::Query::NodesDocument { instance, path }).await? {
        v::ResponseBody::NodesDocument(doc) => Ok(doc),
        other => anyhow::bail!("Expected nodes document, received {other:?}"),
    }
}

fn save_outcome(
    body: v::ResponseBody,
    failure_fallback: &str,
    expected_label: &str,
) -> Result<String> {
    match body {
        v::ResponseBody::SaveOutcome(outcome) => {
            if matches!(
                outcome.state,
                v::SaveState::Applied | v::SaveState::NextStart
            ) {
                Ok(if outcome.message.is_empty() {
                    "Validated and saved; configuration applied where supported".into()
                } else {
                    outcome.message
                })
            } else {
                anyhow::bail!(
                    "{}",
                    if outcome.message.is_empty() {
                        failure_fallback
                    } else {
                        &outcome.message
                    }
                )
            }
        }
        other => anyhow::bail!("Expected {expected_label}, received {other:?}"),
    }
}

pub async fn save_routing_document(
    p: &Path,
    name: String,
    original: String,
    text: String,
) -> Result<String> {
    save_outcome(
        execute(
            p,
            v::Command::SaveRouting {
                instance: name,
                original,
                text,
            },
        )
        .await?,
        "Save routing configuration failed",
        "saved routing outcome",
    )
}

pub async fn save_nodes_document(
    p: &Path,
    name: String,
    path: Option<PathBuf>,
    original: Option<String>,
    text: String,
) -> Result<String> {
    save_outcome(
        execute(
            p,
            v::Command::SaveNodes {
                instance: name,
                path,
                original,
                text,
            },
        )
        .await?,
        "Save nodes configuration failed",
        "saved nodes outcome",
    )
}

pub async fn save_bundle(
    p: &Path,
    name: String,
    files: Vec<BundleFileWrite>,
) -> Result<String> {
    save_outcome(
        execute(
            p,
            v::Command::SaveBundle {
                instance: name,
                files,
            },
        )
        .await?,
        "Save configuration bundle failed",
        "saved bundle outcome",
    )
}

pub fn save_document(
    p: &Path,
    name: String,
    original: String,
    text: String,
) -> futures_util::future::BoxFuture<'_, Result<String>> {
    Box::pin(async move {
        save_outcome(
            execute(
                p,
                v::Command::SaveConfig {
                    instance: name,
                    original,
                    text,
                },
            )
            .await?,
            "Save configuration failed",
            "saved outcome",
        )
    })
}

pub async fn node_tags(socket: &Path, instance: String) -> Result<Vec<String>> {
    match query(socket, v::Query::NodeTags { instance }).await? {
        v::ResponseBody::NodeTags(tags) => Ok(tags),
        other => anyhow::bail!("Expected node tags, received {other:?}"),
    }
}

pub async fn subscription_nodes(
    socket: &Path,
    instance: String,
) -> Result<BTreeMap<String, SubscriptionNodes>> {
    match query(socket, v::Query::SubscriptionNodes { instance }).await? {
        v::ResponseBody::SubscriptionNodes(nodes) => Ok(nodes),
        other => anyhow::bail!("Expected subscription nodes, received {other:?}"),
    }
}

pub async fn diagnostic_targets(socket: &Path, instance: String) -> Result<Vec<String>> {
    match query(socket, v::Query::DiagnosticTargets { instance }).await? {
        v::ResponseBody::DiagnosticTargets(value) => Ok(serde_json::from_value(value)?),
        other => anyhow::bail!("Expected diagnostic targets, received {other:?}"),
    }
}

pub fn decode_runtime_snapshot(body: v::ResponseBody) -> Result<astra_model::runtime::Snapshot> {
    let value = match body {
        v::ResponseBody::Local(value) => value,
        other => anyhow::bail!("Expected runtime snapshot, received {other:?}"),
    };
    if let Some(inner) = value.get("snapshot") {
        Ok(serde_json::from_value(inner.clone())?)
    } else if value.get("telemetry").is_some() {
        let view: astra_model::runtime::RuntimeView = serde_json::from_value(value)?;
        Ok(view.snapshot)
    } else {
        Ok(serde_json::from_value(value)?)
    }
}

#[cfg(unix)]
pub async fn prepare_elevation(
    socket: &Path,
    instance: String,
    expected_pid: Option<u32>,
) -> Result<astra_platform::unix_handoff::Offer> {
    match request(
        socket,
        v::RequestBody::Local(v::LocalCommand::PrepareElevation {
            instance,
            expected_pid,
        }),
    )
    .await?
    {
        v::ResponseBody::Local(value) => Ok(serde_json::from_value(value)?),
        other => anyhow::bail!("Expected elevation offer, received {other:?}"),
    }
}

pub async fn wait_elevation(
    socket: &Path,
    instance: String,
    ticket: String,
) -> Result<astra_model::runtime::Snapshot> {
    let body = request(
        socket,
        v::RequestBody::Local(v::LocalCommand::WaitElevation { instance, ticket }),
    )
    .await?;
    decode_runtime_snapshot(body)
}

pub async fn cancel_elevation(socket: &Path, instance: String, ticket: String) -> Result<()> {
    request(
        socket,
        v::RequestBody::Local(v::LocalCommand::CancelElevation { instance, ticket }),
    )
    .await?;
    Ok(())
}

pub fn done_message(body: v::ResponseBody) -> Result<String> {
    match body {
        v::ResponseBody::Done { message } => Ok(message),
        v::ResponseBody::Task(t) => {
            anyhow::ensure!(matches!(t.state, v::TaskState::Complete), "{}", t.message);
            Ok(t.message)
        }
        v::ResponseBody::Local(value) => Ok(match value {
            serde_json::Value::String(s) => s,
            other => serde_json::to_string(&other)?,
        }),
        other => Ok(serde_json::to_string(&other)?),
    }
}

/// Dispatch one headless CLI / test action directly over v2 and return its text result.
pub fn run_cli(
    socket: &Path,
    action: Action,
) -> futures_util::future::BoxFuture<'_, Result<String>> {
    Box::pin(async move {
        match action {
            Action::Shutdown => done_message(execute(socket, v::Command::Shutdown).await?),
            Action::Add(instance) => done_message(
                execute(
                    socket,
                    v::Command::Add {
                        name: instance.name,
                        config: instance.config,
                    },
                )
                .await?,
            ),
            other => anyhow::bail!("Unsupported CLI action: {other:?}"),
        }
    })
}

#[cfg(test)]
#[path = "test/protocol_test.rs"]
mod tests;
