//! Typed management v2 client transport and lightweight frontend UI actions.
use anyhow::Result;
pub use astra_ipc::management::v2::{
    self, updates, InstanceDetails, LogChunk, LogCursor, LogLevel, LogSession, StoragePaths,
    SubscriptionNodes,
};
use astra_ipc::management::{v2 as v, ManagerClient};
pub use astra_model::CoreKind as Kind;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instance {
    pub name: String,
    pub kind: Kind,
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
        kind: Kind,
    },
    Remove(String),
    Start(String),
    StartSilent(String),
    ForceStart(String),
    Stop(String),
    Restart(String),
    Reload(String),
    SetConfig(String, PathBuf),
    Read(String),
    ReadRouting(String),
    Save {
        name: String,
        original: String,
        text: String,
    },
    SaveRouting {
        name: String,
        original: String,
        text: String,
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
    UpdateSubscriptions(String),
    Runtime {
        name: String,
        command: astra_model::runtime::Command,
        expected_pid: Option<u32>,
    },
    UpdateStatus,
    UpdateOperationStatus {
        operation_id: String,
    },
    UpdateTransaction {
        request: updates::UpdateRequest,
    },
    UpdatePackage(PathBuf),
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
            Self::Add(_) => "Add instance",
            Self::Create { .. } => "Create instance",
            Self::Remove(_) => "Remove instance",
            Self::Start(_) | Self::StartSilent(_) => "Start",
            Self::ForceStart(_) => "Force start",
            Self::Stop(_) => "Stop",
            Self::Restart(_) => "Restart",
            Self::Reload(_) => "Reload",
            Self::SetConfig(_, _) => "Config path",
            Self::Read(_) => "Read configuration",
            Self::ReadRouting(_) => "Read routing rules",
            Self::Save { .. } => "Save",
            Self::SaveRouting { .. } => "Save routing rules",
            Self::CloneConfig(_, _) => "Copy config",
            Self::Validate(_) => "Validate",
            Self::Logs(_) => "Logs",
            Self::Shutdown => "Stop all",
            Self::SetLogLevel { .. } => "Set log level",
            Self::Diagnostics(_) => "Connectivity / Exit IP",
            Self::ExplainRoute { .. } => "Route explanation",
            Self::UpdateSubscriptions(_) => "Update subscriptions",
            Self::Runtime { .. } => "Runtime change",
            Self::UpdateStatus | Self::UpdateOperationStatus { .. } => "Update status",
            Self::UpdateTransaction { .. } => "Apply update",
            Self::UpdatePackage(_) => "Import update package",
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

pub fn kind_to_v2(k: Kind) -> v::InstanceKind {
    match k {
        Kind::Core => v::InstanceKind::Core,
        Kind::Server => v::InstanceKind::Server,
    }
}

pub fn runtime_to_v2(c: astra_model::runtime::Command) -> v::RuntimeCommand {
    use astra_model::runtime::Command as C;
    use v::RuntimeCommand as R;
    match c {
        C::Snapshot => R::Snapshot,
        C::SetMode(x) => R::SetMode(x),
        C::Select { group, member } => R::Select { group, member },
        C::TestGroup(x) => R::TestGroup(x),
        C::Disconnect(x) => R::Disconnect(x.map(|x| x.to_string())),
        C::SystemProxy(x) => R::SystemProxy(x),
        C::Tun(x) => R::Tun(x),
        C::Reset => R::Reset,
        C::AllowLan(x) => R::AllowLan(x),
        C::SetChain { group, members } => R::SetChain { group, members },
    }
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
                    kind: i.kind.into(),
                    config: i.config,
                },
                pid: i.pid,
                state: i.state,
                uptime: i.uptime_secs.parse().unwrap_or(0),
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
        "Manager protocol or build mismatch (expected protocol v{}, build {}; got protocol v{}, build {}). Run maintenance restart to switch to the current manager.",
        v::VERSION,
        env!("CARGO_PKG_VERSION"),
        hello.version,
        hello.build_id,
    );
    Ok(())
}

pub async fn request(socket: &Path, body: v::RequestBody) -> Result<v::ResponseBody> {
    let endpoint = TARGET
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
        });
    let request = v::Request::new(id(), body);
    ManagerClient::new(endpoint)
        .request_v2(request)
        .await?
        .result
        .map_err(|e| anyhow::anyhow!("{:?}: {}", e.code, e.message))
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
        let operation = request(
            p,
            v::RequestBody::Execute {
                operation_id: operation_id.clone(),
                command: c,
            },
        );
        tokio::pin!(operation);
        let mut timer = tokio::time::interval(Duration::from_millis(500));
        let mut cursor = None;
        loop {
            tokio::select! {
                result = &mut operation => return result,
                _ = timer.tick() => {
                    if let Ok(v::ResponseBody::Events(batch)) = query(p, v::Query::Events { after: cursor.clone(), limit: Some(128) }).await {
                        cursor = Some(batch.cursor);
                        for event in batch.events {
                            if event.operation_id.as_deref() == Some(&operation_id) {
                                // Structured payloads travel as JSON so observers keep their counts.
                                match &event.payload {
                                    Some(v::EventPayload::Installation(progress)) => {
                                        if let Ok(detail) = serde_json::to_string(progress) {
                                            astra_ipc::progress::report(event.kind, detail);
                                        }
                                    }
                                    _ => astra_ipc::progress::report(event.kind, event.message),
                                }
                            }
                        }
                    }
                }
            }
        }
    })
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

pub async fn monitor(socket: &Path, name: String) -> Result<v::MonitorSnapshot> {
    match query(
        socket,
        v::Query::Monitor {
            instance: name.clone(),
        },
    )
    .await?
    {
        v::ResponseBody::Monitor(mut snapshot) => {
            snapshot.instance = name;
            Ok(snapshot)
        }
        other => anyhow::bail!("Expected monitor snapshot, received {other:?}"),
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

/// Sessions of a log source; empty for managers that predate log sessions.
pub async fn log_sessions(socket: &Path, name: &str) -> Vec<v::LogSession> {
    match query(
        socket,
        v::Query::LogSessions {
            instance: name.to_owned(),
        },
    )
    .await
    {
        Ok(v::ResponseBody::LogSessions(sessions)) => sessions,
        _ => vec![],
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

pub async fn save_routing_document(
    p: &Path,
    name: String,
    original: String,
    text: String,
) -> Result<String> {
    match execute(
        p,
        v::Command::SaveRouting {
            instance: name,
            original,
            text,
        },
    )
    .await?
    {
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
                        "Save routing configuration failed"
                    } else {
                        &outcome.message
                    }
                )
            }
        }
        other => anyhow::bail!("Expected saved routing outcome, received {other:?}"),
    }
}

pub fn save_document(
    p: &Path,
    name: String,
    original: String,
    text: String,
) -> futures_util::future::BoxFuture<'_, Result<String>> {
    Box::pin(async move {
        let draft_id = id();
        let v::ResponseBody::Draft(d) = request(
            p,
            v::RequestBody::Drafts(v::DraftCommand::Open {
                instance: name,
                draft_id: draft_id.clone(),
            }),
        )
        .await?
        else {
            anyhow::bail!("Expected draft")
        };
        anyhow::ensure!(
            d.original == original,
            "File changed on disk; reopen before editing"
        );
        let v::ResponseBody::Draft(d) = request(
            p,
            v::RequestBody::Drafts(v::DraftCommand::Edit {
                draft_id: draft_id.clone(),
                expected_revision: d.revision,
                text,
            }),
        )
        .await?
        else {
            anyhow::bail!("Expected draft")
        };
        match request(
            p,
            v::RequestBody::Drafts(v::DraftCommand::Save {
                draft_id,
                expected_revision: d.revision,
                expected_source_revision: d.source_revision,
                operation_id: id(),
            }),
        )
        .await?
        {
            v::ResponseBody::Draft(d) => Ok(d
                .last_save
                .filter(|s| !s.message.is_empty())
                .map(|s| s.message)
                .unwrap_or_else(|| {
                    "Validated and saved; configuration applied where supported".into()
                })),
            other => anyhow::bail!("Expected saved draft, received {other:?}"),
        }
    })
}

pub async fn prepare_config(socket: &Path, instance: String) -> Result<String> {
    match execute(socket, v::Command::PrepareConfig { instance }).await? {
        v::ResponseBody::Done { message } => Ok(message),
        v::ResponseBody::Document(doc) => Ok(doc.text),
        v::ResponseBody::Task(t) => {
            anyhow::ensure!(matches!(t.state, v::TaskState::Complete), "{}", t.message);
            Ok(t.message)
        }
        other => anyhow::bail!("Expected config preparation response, received {other:?}"),
    }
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

pub async fn explain_route(
    socket: &Path,
    instance: String,
    request: astra_model::RouteRequest,
) -> Result<astra_model::control::RouteExplanation> {
    match execute(
        socket,
        v::Command::ExplainRoute {
            instance,
            request: v::RouteQuery {
                host: request.target.host,
                port: request.target.port,
                network: request.network,
                inbound: request.inbound,
                destination_ip: request.destination_ip,
                process: request.process,
            },
        },
    )
    .await?
    {
        v::ResponseBody::RouteExplanation(value) => Ok(serde_json::from_value(value)?),
        other => anyhow::bail!("Expected route explanation, received {other:?}"),
    }
}

pub async fn update_status(socket: &Path) -> Result<updates::UpdateStatus> {
    decode_update_status(query(socket, v::Query::UpdateStatus).await?)
}

pub async fn update_operation_status(
    socket: &Path,
    operation_id: String,
) -> Result<updates::UpdateStatus> {
    decode_update_status(query(socket, v::Query::UpdateOperationStatus { operation_id }).await?)
}

pub async fn update_transaction(
    socket: &Path,
    request: updates::UpdateRequest,
) -> Result<updates::UpdateStatus> {
    let operation_id = request.operation_id.clone();
    decode_update_status(execute_id(socket, operation_id, v::Command::Update { request }).await?)
}

pub async fn update_package(socket: &Path, package: PathBuf) -> Result<updates::UpdateStatus> {
    decode_update_status(
        execute(
            socket,
            v::Command::Update {
                request: updates::UpdateRequest::new(updates::UpdateIntent::Stage { package }),
            },
        )
        .await?,
    )
}

fn decode_update_status(body: v::ResponseBody) -> Result<updates::UpdateStatus> {
    match body {
        v::ResponseBody::UpdateStatus(status) => {
            anyhow::ensure!(
                status.schema_version == 1,
                "This manager does not support the update transaction view"
            );
            Ok(*status)
        }
        other => anyhow::bail!("Expected update status, received {other:?}"),
    }
}

pub fn decode_runtime_snapshot(body: v::ResponseBody) -> Result<astra_model::runtime::Snapshot> {
    let value = match body {
        v::ResponseBody::Runtime(v::RuntimeSnapshot::Client(value))
        | v::ResponseBody::Local(value) => value,
        other => anyhow::bail!("Expected runtime snapshot, received {other:?}"),
    };
    if value.get("snapshot").is_some() {
        let view: astra_model::runtime::RuntimeView = serde_json::from_value(value)?;
        Ok(view.snapshot)
    } else {
        Ok(serde_json::from_value(value)?)
    }
}

pub fn decode_runtime_view(body: v::ResponseBody) -> Result<astra_model::runtime::RuntimeView> {
    match body {
        v::ResponseBody::Runtime(v::RuntimeSnapshot::Client(value)) => {
            Ok(serde_json::from_value(value)?)
        }
        other => anyhow::bail!("Expected client runtime view, received {other:?}"),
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
                        kind: kind_to_v2(instance.kind),
                        config: instance.config,
                    },
                )
                .await?,
            ),
            Action::UpdateStatus => Ok(serde_json::to_string(&update_status(socket).await?)?),
            Action::UpdatePackage(package) => Ok(serde_json::to_string(
                &update_package(socket, package).await?,
            )?),
            Action::UpdateTransaction { request } => Ok(serde_json::to_string(
                &update_transaction(socket, request).await?,
            )?),
            other => anyhow::bail!("Unsupported CLI action: {other:?}"),
        }
    })
}

#[cfg(test)]
#[path = "test/protocol_test.rs"]
mod tests;
