use crate::manager::{
    validate_name, ActivityTracker, InstanceSupervisor, SupervisedInstance, SupervisorCommand,
    SupervisorResult,
};
use crate::registry;
use anyhow::{Context, Result};
use astra_ipc::management::{config::ManagerConfig, v2::*};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};
use tokio::{io::AsyncWriteExt, sync::Mutex as AsyncMutex};
mod core_network;
mod network_batch;
#[cfg(test)]
#[path = "test/agent_test.rs"]
mod tests;

fn program_info() -> ProgramInfo {
    use astra_platform::program_info::FeatureSupport as Feature;
    ProgramInfo::collect(
        astra_platform::build_info!(),
        vec![
            Feature::new(
                "instances",
                "Instance management",
                true,
                "Manage core and server instances; core binaries are installed separately.",
            ),
            Feature::new(
                "documents",
                "Configuration editor",
                true,
                "Typed configuration schemas, editing and validation.",
            ),
            Feature::new(
                "monitor",
                "Monitoring",
                true,
                "Process metrics, connections and logs; live data requires a running core.",
            ),
            Feature::new(
                "diagnostics",
                "Network diagnostics",
                true,
                "Core-provided diagnostics and routing explanations.",
            ),
            Feature::new(
                "subscriptions",
                "Subscriptions",
                true,
                "Subscription and rule data management.",
            ),
        ],
    )
}

pub struct AgentService {
    pub config: ManagerConfig,
    pub identity: Agent,
    pub(crate) registry: crate::registry::Registry,
    pub(crate) activity: Arc<ActivityTracker>,
    mutation: AsyncMutex<()>,
    diagnostics: Arc<crate::network::Scheduler>,
    network_state: astra_platform::network_snapshot::Sampler,
    capacity: tokio::sync::Semaphore,
    native: std::sync::OnceLock<InstanceSupervisor>,
    uncertain: std::sync::Mutex<std::collections::HashMap<String, Task>>,
}
// A started server remains a transaction-owned candidate until readiness is
// committed. Cancellation must not leave it alive while this manager survives.
struct ServerCandidate(Option<std::process::Child>);
impl ServerCandidate {
    fn kill_and_wait(mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
impl std::ops::Deref for ServerCandidate {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().unwrap()
    }
}
impl std::ops::DerefMut for ServerCandidate {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().unwrap()
    }
}
impl Drop for ServerCandidate {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

/// Process lifecycle endpoints and bookkeeping files for one registered `astra-server-core`.
struct ServerSlot {
    endpoint: PathBuf,
    record: PathBuf,
    exit_record: PathBuf,
}

impl ServerSlot {
    async fn call(
        &self,
        action: astra_ipc::management::server::Action,
    ) -> Result<astra_ipc::management::server::Reply> {
        astra_ipc::management::server::call(&self.endpoint, action).await
    }

    fn read_record(&self) -> Result<Option<astra_model::control::Identity>> {
        match astra_platform::storage::read_bounded(&self.record, 64 * 1024) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn write_record(&self, identity: &astra_model::control::Identity) -> Result<()> {
        astra_platform::storage::write_json(&self.record, identity).map_err(Into::into)
    }

    fn remove_record(&self) -> Result<()> {
        match std::fs::remove_file(&self.record) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn recover_stale_endpoint(&self) -> Result<bool> {
        if self.endpoint.exists() {
            return astra_platform::platform::recover_stale_endpoint(&self.endpoint)
                .map_err(Into::into);
        }
        Ok(false)
    }

    fn snapshot_from_reply(reply: &astra_ipc::management::server::Reply) -> ServerSnapshot {
        ServerSnapshot {
            pid: reply.pid,
            uptime_secs: reply.uptime_secs.to_string(),
            active: reply.active.to_string(),
            accepted: reply.accepted.to_string(),
            rejected: reply.rejected.to_string(),
            upload: reply.upload.to_string(),
            download: reply.download.to_string(),
            listeners: reply.listeners.clone(),
        }
    }

    async fn wait_exit(
        process: &astra_model::control::ProcessIdentity,
        limit: std::time::Duration,
    ) -> std::result::Result<std::io::Result<()>, tokio::time::error::Elapsed> {
        tokio::time::timeout(limit, async {
            while astra_platform::lifecycle::matches_live(process)? {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Ok(())
        })
        .await
    }

    fn spawn_exit_reaper(self, mut child: std::process::Child, boot_id: String) {
        std::thread::spawn(move || {
            let result = child.wait();
            let _ = astra_platform::storage::write_json(
                &self.exit_record,
                &serde_json::json!({
                    "boot_id": boot_id,
                    "exit": result.map(|status| status.to_string()).unwrap_or_else(|e| e.to_string()),
                    "timestamp_ms": registry::now()
                }),
            );
        });
    }
}

impl AgentService {
    pub(crate) async fn retain_network(&self) -> Result<()> {
        loop {
            self.registry.prune_network()?;
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        }
    }
    pub(crate) async fn stop_network(&self) -> Result<crate::network::Pause> {
        self.diagnostics.pause().await
    }
    pub fn new(config: ManagerConfig) -> Result<Arc<Self>> {
        crate::private_dir(&config.state_dir)?;
        crate::private_dir(&config.config_dir)?;
        let identity = Agent {
            id: config.agent.id.clone(),
            name: config.agent.name.clone(),
            boot_id: uuid::Uuid::new_v4().to_string(),
            online: true,
            last_seen_ms: registry::now(),
        };
        let registry =
            crate::registry::Registry::open(&config.state_dir, config.limits.event_buffer)?;
        let capacity = tokio::sync::Semaphore::new(config.limits.concurrent_tasks.max(1));
        let diagnostics = crate::network::Scheduler::new(registry.clone());
        let activity = Arc::new(ActivityTracker::new());
        Ok(Arc::new(Self {
            config,
            identity,
            registry,
            activity,
            mutation: AsyncMutex::new(()),
            diagnostics,
            network_state: Default::default(),
            capacity,
            native: std::sync::OnceLock::new(),
            uncertain: Default::default(),
        }))
    }
    pub async fn start_native(&self) -> Result<tokio::task::JoinHandle<Result<()>>> {
        let legacy = self.config.state_dir.join("manager.sock");
        if legacy.exists() {
            astra_platform::platform::recover_stale_manager_endpoint(&legacy).context("An older manager endpoint still exists; stop its owner before starting management v2")?;
        }
        anyhow::ensure!(!legacy.exists(),"An older manager endpoint still exists; stop its owner and inspect retained cores before starting management v2");
        anyhow::ensure!(self.native.get().is_none(), "Native actor already started");
        let (client, task) = crate::manager::start_native(
            self.config.state_dir.clone(),
            self.config.config_dir.clone(),
            self.config.bin_dir.clone(),
            self.config.runtime_dir.clone(),
            self.registry.clone(),
            self.activity.clone(),
        )
        .await?;
        client.attach_network_scheduler(self.diagnostics.clone())?;
        self.native
            .set(client)
            .map_err(|_| anyhow::anyhow!("Native actor already started"))?;
        Ok(task)
    }
    pub(crate) fn supervisor(&self) -> Result<&InstanceSupervisor> {
        self.native.get().context("Native actor not initialized")
    }
    fn servers(&self) -> Result<Vec<(String, PathBuf)>> {
        self.registry.servers()
    }
    fn server_path(&self, name: &str) -> Result<Option<PathBuf>> {
        Ok(self
            .servers()?
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, p)| p))
    }
    /// The log session source of a viewer name: frontend logs, a server core
    /// (`server-<name>`) or a known managed instance.
    async fn log_source(&self, instance: &str) -> Result<String> {
        if let Some(source) = crate::tui_log::source_name(instance) {
            return Ok(source.into());
        }
        if self.server_path(instance)?.is_some() {
            return Ok(format!("server-{instance}"));
        }
        anyhow::ensure!(
            self.supervisor()?
                .list()
                .await?
                .iter()
                .any(|r| r.instance.name == instance),
            crate::error::message(ErrorCode::NotFound, "instance not found")
        );
        Ok(instance.into())
    }
    fn server_endpoint(&self, name: &str) -> PathBuf {
        self.config.state_dir.join(format!("server-{name}.sock"))
    }
    fn server_record(&self, name: &str) -> PathBuf {
        self.config
            .state_dir
            .join(format!("server-{name}.process.json"))
    }
    fn server_slot(&self, name: &str) -> ServerSlot {
        ServerSlot {
            endpoint: self.server_endpoint(name),
            record: self.server_record(name),
            exit_record: self
                .config
                .state_dir
                .join(format!("server-{name}.exit.json")),
        }
    }
    fn server_binary(&self) -> PathBuf {
        self.config
            .bin_dir
            .join(astra_platform::platform::executable("astra-server-core"))
    }
    fn server_command_builder(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(self.server_binary());
        command.envs(
            self.config
                .runtime_dir
                .as_ref()
                .map(|path| ("ASTRA_RUNTIME_DIR", path)),
        );
        command
    }
    fn server_std_command(&self) -> std::process::Command {
        let mut command = std::process::Command::new(self.server_binary());
        command.envs(
            self.config
                .runtime_dir
                .as_ref()
                .map(|path| ("ASTRA_RUNTIME_DIR", path)),
        );
        command
    }
    pub async fn handle(&self, request: Request) -> Response {
        self.activity.touch();
        // Keep the dispatch state out of callers such as the reconnect handshake.
        // Windows' 1 MiB main stack otherwise overflows when nested futures poll.
        Box::pin(self.handle_inner(request)).await
    }
    async fn handle_inner(&self, request: Request) -> Response {
        let id = request.id.clone();
        if request.version != VERSION {
            return Response::error(id, ErrorCode::VersionMismatch, "Management v2 is required");
        }
        let result = match request.body {
            RequestBody::Local(command) => self.local(command).await,
            RequestBody::Query(query) => self.query(query).await,
            RequestBody::Execute {
                operation_id,
                command,
            } => {
                if matches!(
                    command,
                    Command::NetworkDiagnostics { .. } | Command::NetworkDiagnosticsBatch { .. }
                ) {
                    return match self.submit_network(operation_id, command).await {
                        Ok(task) => Response::success(id, ResponseBody::Task(task)),
                        Err(error) => crate::error::response(id, error),
                    };
                }
                if matches!(command, Command::CancelTask { .. }) {
                    return match self.execute(operation_id, command).await {
                        Ok(value) => Response::success(id, value),
                        Err(error) => crate::error::response(id, error),
                    };
                }
                let _capacity = match self.capacity.acquire().await {
                    Ok(permit) => permit,
                    Err(error) => return crate::error::response(id, error.into()),
                };
                let _serial = self.mutation.lock().await;
                self.execute(operation_id, command).await
            }
        };
        match result {
            Ok(value) => Response::success(id, value),
            Err(error) => crate::error::response(id, error),
        }
    }
    async fn local(&self, command: LocalCommand) -> Result<ResponseBody> {
        let _serial = self.mutation.lock().await;
        let command = match command {
            LocalCommand::WaitElevation { instance, ticket } => {
                let name = self.registry.resolve(&instance)?;
                let snapshot = self.supervisor()?.wait_elevation(&name, &ticket).await?;
                return Ok(ResponseBody::Local(serde_json::to_value(snapshot)?));
            }
            LocalCommand::PrepareElevation {
                instance,
                expected_pid,
            } => SupervisorCommand::PrepareElevation {
                name: self.registry.resolve(&instance)?,
                expected_pid,
            },
            LocalCommand::CancelElevation { instance, ticket } => {
                SupervisorCommand::CancelElevation {
                    name: self.registry.resolve(&instance)?,
                    ticket,
                }
            }
            LocalCommand::EnableTun {
                instance,
                expected_pid,
            } => SupervisorCommand::Runtime {
                name: self.registry.resolve(&instance)?,
                command: astra_model::runtime::Command::Tun(true),
                expected_pid,
            },
        };
        let value = match self.supervisor()?.execute(command).await? {
            SupervisorResult::ElevationOffer(value) => value,
            SupervisorResult::Runtime(snapshot) => serde_json::to_value(snapshot)?,
            SupervisorResult::Done(message) => serde_json::Value::String(message),
            _ => anyhow::bail!("Unexpected local supervisor response"),
        };
        Ok(ResponseBody::Local(value))
    }
    async fn query(&self, mut query: Query) -> Result<ResponseBody> {
        match &mut query {
            Query::NetworkCore { instance }
            | Query::FakeIpLookup { instance, .. }
            | Query::Runtime { instance }
            | Query::Monitor { instance }
            | Query::Document { instance }
            | Query::RoutingDocument { instance }
            | Query::Capabilities { instance }
            | Query::NodeTags { instance }
            | Query::SubscriptionNodes { instance }
            | Query::DiagnosticTargets { instance }
            | Query::ExitProbe { instance, .. }
            | Query::LogLevel { instance }
            | Query::Logs { instance }
            | Query::LogChunk { instance, .. }
            | Query::LogSessions { instance } => {
                *instance = self.registry.resolve(instance)?;
            }
            _ => {}
        }
        Ok(match query {
            Query::NetworkCore { instance } => {
                ResponseBody::NetworkCore(self.network_core(instance).await?)
            }
            Query::FakeIpLookup {
                instance,
                addresses,
            } => ResponseBody::FakeIpLookup(self.fake_ip_lookup(instance, addresses).await?),
            Query::RunningProcesses { filter } => {
                anyhow::ensure!(filter.len() <= 4096, "process search exceeds 4096 bytes");
                let (programs, truncated) = tokio::task::spawn_blocking(move || {
                    astra_platform::process_routing::search_processes(&filter)
                })
                .await?;
                ResponseBody::RunningProcesses {
                    programs,
                    truncated,
                }
            }
            Query::NetworkState => {
                ResponseBody::NetworkState(self.network_state.sample(&self.identity.id).await)
            }
            Query::NetworkReport {
                operation_id,
                cursor,
            } => {
                if let Some(error) = self.diagnostics.outcome_failure(&operation_id) {
                    anyhow::bail!(crate::error::message(
                        astra_ipc::management::v2::ErrorCode::OutcomeUnknown,
                        format!(
                            "outcome unknown: diagnostic outcome could not be persisted: {error}"
                        )
                    ));
                }
                ResponseBody::NetworkReport(
                    self.registry
                        .network_report(&operation_id, cursor.as_deref())?,
                )
            }
            Query::Hello => ResponseBody::Hello(Hello {
                version: VERSION,
                role: "agent".into(),
                epoch: self.identity.boot_id.clone(),
                build_id: env!("CARGO_PKG_VERSION").into(),
            }),
            Query::ProgramInfo => ResponseBody::ProgramInfo(program_info()),
            Query::Agents => ResponseBody::Agents(vec![Agent {
                last_seen_ms: registry::now(),
                ..self.identity.clone()
            }]),
            Query::Instances => ResponseBody::Instances(self.instances().await?),
            Query::Monitor { instance } => {
                let mut sample: MonitorSnapshot = if self.server_path(&instance)?.is_some() {
                    crate::monitor::server(&instance, &self.server_endpoint(&instance)).await?
                } else {
                    self.supervisor()?.monitor(&instance).await?
                };
                sample.instance = self.registry.identity(&instance)?;
                ResponseBody::Monitor(sample)
            }
            Query::Document { instance } => ResponseBody::Document(self.document(&instance).await?),
            Query::RoutingDocument { instance } => {
                ResponseBody::Document(self.routing_document(&instance).await?)
            }
            Query::Capabilities { instance } => ResponseBody::Capabilities(
                self.instances()
                    .await?
                    .into_iter()
                    .find(|i| i.name == instance || i.id == instance)
                    .ok_or_else(|| {
                        crate::error::message(ErrorCode::NotFound, "instance not found")
                    })?
                    .capabilities,
            ),
            Query::NodeTags { instance } => {
                ResponseBody::NodeTags(self.supervisor()?.node_tags(&instance).await?)
            }
            Query::SubscriptionNodes { instance } => ResponseBody::SubscriptionNodes(
                self.supervisor()?.subscription_nodes(&instance).await?,
            ),
            Query::DiagnosticTargets { instance } => ResponseBody::DiagnosticTargets(
                serde_json::to_value(self.supervisor()?.diagnostic_targets(&instance).await?)?,
            ),
            Query::ExitProbe {
                instance,
                outbound,
                ip,
                keep_alive_secs,
            } => {
                let probe = self
                    .supervisor()?
                    .exit_probe(
                        &instance,
                        astra_model::diagnostics::ProbeRequest { outbound, ip },
                        keep_alive_secs.map(|secs| std::time::Duration::from_secs(secs.into())),
                    )
                    .await?;
                ResponseBody::ExitProbe(serde_json::to_value(probe)?)
            }
            Query::LogLevel { instance } => {
                anyhow::ensure!(
                    self.server_path(&instance)?.is_none(),
                    crate::error::message(
                        astra_ipc::management::v2::ErrorCode::Unsupported,
                        "Unsupported: server cores do not expose a configurable log capture level"
                    )
                );
                ResponseBody::LogLevel(self.supervisor()?.log_level(&instance).await?)
            }
            Query::StoragePaths => ResponseBody::StoragePaths(StoragePaths {
                config: self.config.config_dir.clone(),
                state: self.config.state_dir.clone(),
            }),
            Query::Runtime { instance } => {
                if self.server_path(&instance)?.is_some() {
                    let reply = self
                        .server_slot(&instance)
                        .call(astra_ipc::management::server::Action::Status)
                        .await?;
                    ResponseBody::Runtime(RuntimeSnapshot::Server(ServerSlot::snapshot_from_reply(
                        &reply,
                    )))
                } else {
                    let row = self
                        .supervisor()?
                        .list()
                        .await?
                        .into_iter()
                        .find(|r| r.instance.name == instance)
                        .ok_or_else(|| {
                            crate::error::message(ErrorCode::NotFound, "instance not found")
                        })?;
                    anyhow::ensure!(
                        row.instance.kind == astra_model::CoreKind::Core,
                        crate::error::message(
                            astra_ipc::management::v2::ErrorCode::Unsupported,
                            "Unsupported: core runtime snapshot unavailable"
                        )
                    );
                    ResponseBody::Runtime(RuntimeSnapshot::Client(
                        self.supervisor()?.runtime_sample(&instance).await?,
                    ))
                }
            }
            Query::Logs { instance } => {
                let text = if self.server_path(&instance)?.is_some() {
                    self.server_slot(&instance)
                        .call(astra_ipc::management::server::Action::Logs)
                        .await?
                        .logs
                } else {
                    self.supervisor()?.logs(&instance).await?
                };
                ResponseBody::Logs { text }
            }
            Query::LogSessions { instance } => {
                let source = self.log_source(&instance).await?;
                let current =
                    astra_platform::log_sessions::current(&self.config.state_dir, &source);
                ResponseBody::LogSessions(
                    astra_platform::log_sessions::list(&self.config.state_dir, &source)
                        .into_iter()
                        .map(|session| LogSession {
                            current: current.as_ref() == Some(&session.path),
                            id: session.id,
                            started_ms: session.started_ms.to_string(),
                            size: session.size.to_string(),
                        })
                        .collect(),
                )
            }
            Query::LogChunk {
                instance,
                cursor,
                session,
            } => {
                let source = self.log_source(&instance).await?;
                let path = match session {
                    Some(id) => Some(
                        astra_platform::log_sessions::resolve(&self.config.state_dir, &source, &id)
                            .ok_or_else(|| {
                                crate::error::message(ErrorCode::NotFound, "log session not found")
                            })?,
                    ),
                    None => astra_platform::log_sessions::current(&self.config.state_dir, &source),
                };
                let chunk = match path {
                    Some(path) => {
                        tokio::task::spawn_blocking(move || {
                            crate::log_stream::read_chunk(&path, cursor.as_ref())
                        })
                        .await??
                    }
                    None => LogChunk::Waiting,
                };
                ResponseBody::LogChunk(chunk)
            }
            Query::Tasks { limit } => {
                let mut tasks = self.registry.tasks(limit.unwrap_or(32))?;
                for task in &mut tasks {
                    if let Some(error) = self.diagnostics.outcome_failure(&task.id) {
                        task.state = TaskState::OutcomeUnknown;
                        task.message =
                            format!("Diagnostic outcome could not be persisted: {error}");
                    }
                }
                for task in self.uncertain.lock().unwrap().values() {
                    tasks.retain(|existing| existing.id != task.id);
                    tasks.push(task.clone());
                }
                ResponseBody::Tasks(tasks)
            }
            Query::Task { operation_id } => {
                if let Some(error) = self.diagnostics.outcome_failure(&operation_id) {
                    anyhow::bail!(crate::error::message(
                        astra_ipc::management::v2::ErrorCode::OutcomeUnknown,
                        format!(
                            "outcome unknown: diagnostic outcome could not be persisted: {error}"
                        )
                    ));
                }
                let uncertain = self.uncertain.lock().unwrap().get(&operation_id).cloned();
                ResponseBody::Task(match uncertain {
                    Some(task) => task,
                    None => self.registry.task(&operation_id)?,
                })
            }
            Query::Events { after, limit } => ResponseBody::Events(
                self.registry
                    .events(after.as_deref(), limit.unwrap_or(128))?,
            ),
        })
    }
    async fn instances(&self) -> Result<Vec<Instance>> {
        let supervised = self.supervisor()?.list().await?;
        let mut rows: Vec<Instance> = supervised
            .into_iter()
            .map(|r| {
                let mut capabilities = vec![
                    "document".into(),
                    "monitor".into(),
                    "start".into(),
                    "stop".into(),
                    "reload".into(),
                    "logs".into(),
                    "restart".into(),
                    "validate".into(),
                    "remove".into(),
                    "set_config".into(),
                    "clone_config".into(),
                    "log_level".into(),
                ];
                if r.details.runtime_supported && r.instance.kind == astra_model::CoreKind::Core {
                    capabilities.push("runtime".into());
                }
                if r.details.diagnostics_supported && r.instance.kind == astra_model::CoreKind::Core
                {
                    capabilities.push("diagnostics".into());
                }
                if r.instance.kind == astra_model::CoreKind::Core {
                    capabilities.push("subscriptions".into());
                }
                if r.instance.kind == astra_model::CoreKind::Core && r.details.explanation_supported
                {
                    capabilities.push("explain_route".into());
                }
                Instance {
                    details: Some(r.details),
                    changed: r.changed,
                    id: r.instance.name.clone(),
                    name: r.instance.name,
                    kind: r.instance.kind.into(),
                    config: r.instance.config,
                    pid: r.pid,
                    state: r.state,
                    uptime_secs: r.uptime.to_string(),
                    capabilities,
                }
            })
            .collect();
        for (name, config) in self.servers()? {
            let slot = self.server_slot(&name);
            let status = slot
                .call(astra_ipc::management::server::Action::Status)
                .await
                .ok();
            let state = if status.is_some() {
                "Running"
            } else if slot.endpoint.exists() {
                "Unreachable"
            } else {
                "Stopped"
            };
            let config_path = config.clone();
            let auto_start = tokio::task::spawn_blocking(move || {
                crate::manager::read_config_auto_start(&config_path)
            })
            .await
            .unwrap_or_else(|error| Err(error.into()));
            rows.push(Instance {
                details: Some(InstanceDetails {
                    config_unavailable: auto_start.is_err(),
                    auto_start: auto_start.unwrap_or(false),
                    listeners: status
                        .as_ref()
                        .map(|r| r.listeners.clone())
                        .unwrap_or_default(),
                    server_status: status.as_ref().map(ServerSlot::snapshot_from_reply),
                    ..Default::default()
                }),
                changed: false,
                id: name.clone(),
                name,
                kind: InstanceKind::Server,
                config,
                pid: status.as_ref().map(|s| s.pid),
                state: state.into(),
                uptime_secs: status.map_or(0, |s| s.uptime_secs).to_string(),
                capabilities: vec![
                    "document".into(),
                    "monitor".into(),
                    "start".into(),
                    "stop".into(),
                    "reload".into(),
                    "logs".into(),
                    "server_status".into(),
                    "restart".into(),
                    "validate".into(),
                    "remove".into(),
                    "set_config".into(),
                    "clone_config".into(),
                ],
            });
        }
        for row in &mut rows {
            row.id = self.registry.identity(&row.name)?;
        }
        Ok(rows)
    }
    async fn document(&self, name: &str) -> Result<Document> {
        let resolved = self.registry.resolve(name)?;
        let name = resolved.as_str();
        let (path, kind) = if let Some(path) = self.server_path(name)? {
            (path, InstanceKind::Server)
        } else {
            let row = self
                .supervisor()?
                .list()
                .await?
                .into_iter()
                .find(|r| r.instance.name == name)
                .ok_or_else(|| crate::error::message(ErrorCode::NotFound, "instance not found"))?;
            (row.instance.config, row.instance.kind.into())
        };
        let path = std::fs::canonicalize(path)?;
        let text = bounded_text(&path)?;
        Ok(Document {
            instance: self.registry.identity(name)?,
            path,
            revision: registry::revision(&text),
            text,
            kind,
        })
    }
    async fn routing_document(&self, name: &str) -> Result<Document> {
        let resolved = self.registry.resolve(name)?;
        let name = resolved.as_str();
        anyhow::ensure!(
            self.server_path(name)?.is_none(),
            crate::error::message(
                ErrorCode::Unsupported,
                "Server instances do not have routing configuration"
            )
        );
        let row = self
            .supervisor()?
            .list()
            .await?
            .into_iter()
            .find(|r| r.instance.name == name)
            .ok_or_else(|| crate::error::message(ErrorCode::NotFound, "instance not found"))?;
        anyhow::ensure!(
            row.instance.kind == astra_model::CoreKind::Core,
            crate::error::message(
                ErrorCode::Unsupported,
                "Server instances do not have routing configuration"
            )
        );
        let core_path = row.instance.config;
        let routing_path =
            tokio::task::spawn_blocking(move || crate::manager::ensure_routing_config(&core_path))
                .await??;
        let path = std::fs::canonicalize(&routing_path)?;
        let text = bounded_text(&path)?;
        Ok(Document {
            instance: self.registry.identity(name)?,
            path,
            revision: registry::revision(&text),
            text,
            kind: InstanceKind::Core,
        })
    }
    async fn submit_network(&self, id: String, command: Command) -> Result<Task> {
        if let Some(error) = self.diagnostics.outcome_failure(&id) {
            anyhow::bail!(crate::error::message(
                astra_ipc::management::v2::ErrorCode::OutcomeUnknown,
                format!("outcome unknown: {error}")
            ));
        }
        let fingerprint = registry::revision(&serde_json::to_string(&command)?);
        if let Some(task) = self.registry.network_existing(&id, &fingerprint)? {
            return Ok(task);
        }
        if let Command::NetworkDiagnosticsBatch { instance, request } = command {
            return self
                .submit_network_batch(id, instance, request, fingerprint)
                .await;
        }
        let Command::NetworkDiagnostics { instance, request } = command else {
            unreachable!()
        };
        crate::network::validate(&request)?;
        let native = self.native.get().cloned();
        let registry = self.registry.clone();
        let scheduler = self.diagnostics.clone();
        self.diagnostics
            .submit_mode(id, fingerprint, false, move |output, cancel| async move {
                if *cancel.borrow() {
                    return Ok(());
                }
                let _project = scheduler.project_permit().await?;
                let instance = registry.resolve(&instance)?;
                native
                    .context("Native actor not initialized")?
                    .network_diagnostic(&instance, request.into_core()?, output, cancel)
                    .await
            })
            .await
    }
    async fn execute(&self, id: String, command: Command) -> Result<ResponseBody> {
        let fingerprint = registry::revision(&serde_json::to_string(&command)?);
        if let Some(result) = self.registry.begin(&id, &fingerprint)? {
            return Ok(self
                .uncertain
                .lock()
                .unwrap()
                .get(&id)
                .cloned()
                .map(ResponseBody::Task)
                .unwrap_or(result));
        }
        let (progress, mut updates) = tokio::sync::watch::channel(None);
        let operation = astra_ipc::progress::scope(progress, self.command(command, &id));
        tokio::pin!(operation);
        let result = loop {
            tokio::select! {
                result=&mut operation=>break result,
                changed=updates.changed()=>{
                    if changed.is_ok(){
                        let event=updates.borrow_and_update().clone();
                        if let Some(event)=event{if let Err(error)=self.registry.event(Some(&id),&event.phase,&event.detail) {eprintln!("Operation {id} progress persistence failed; execution continues: {error:#}");}}
                    }
                }
            }
        };
        // Persist a final step that raced with completion so observers see it.
        let last = updates
            .has_changed()
            .unwrap_or(false)
            .then(|| updates.borrow_and_update().clone())
            .flatten();
        if let Some(event) = last {
            if let Err(error) = self.registry.event(Some(&id), &event.phase, &event.detail) {
                eprintln!("Operation {id} progress persistence failed: {error:#}");
            }
        }
        self.finish_operation(&id, &result)?;
        result
    }
    fn finish_operation(&self, id: &str, result: &Result<ResponseBody>) -> Result<()> {
        let outcome = result
            .as_ref()
            .err()
            .map(registry::FinishOutcome::from_error)
            .unwrap_or(registry::FinishOutcome::Complete);
        // Cancellation receipts must not retain a second, unbudgeted copy of evidence.
        let durable = result.as_ref().ok().map(|response| match response {
            ResponseBody::NetworkReport(report) => {
                ResponseBody::Cancellation(Cancellation::AlreadyFinished(report.message.clone()))
            }
            response => response.clone(),
        });
        if let Err(error) = self.registry.finish(id, durable.as_ref(), outcome) {
            let message = format!("outcome unknown for operation {id}: final result could not be persisted ({error:#}); query this operation before retrying");
            self.uncertain.lock().unwrap().insert(
                id.into(),
                Task {
                    id: id.into(),
                    state: TaskState::OutcomeUnknown,
                    message: message.clone(),
                    started_ms: registry::now(),
                    finished_ms: None,
                },
            );
            return Err(crate::error::message(ErrorCode::OutcomeUnknown, message));
        }
        Ok(())
    }
    async fn command(&self, mut command: Command, operation_id: &str) -> Result<ResponseBody> {
        let _diagnostic_pause = if matches!(&command, Command::Shutdown) {
            Some(self.diagnostics.pause().await?)
        } else {
            None
        };
        match &mut command {
            Command::Remove { instance }
            | Command::Start { instance }
            | Command::StartSilent { instance }
            | Command::ForceStart { instance }
            | Command::Stop { instance }
            | Command::Restart { instance }
            | Command::Reload { instance }
            | Command::Validate { instance }
            | Command::PrepareConfig { instance }
            | Command::Runtime { instance, .. }
            | Command::UpdateSubscriptions { instance }
            | Command::Diagnostics { instance, .. }
            | Command::ExplainRoute { instance, .. }
            | Command::SetLogLevel { instance, .. }
            | Command::CloneConfig { instance, .. }
            | Command::SetConfig { instance, .. }
            | Command::SaveConfig { instance, .. }
            | Command::SaveRouting { instance, .. } => {
                *instance = self.registry.resolve(instance)?;
            }
            _ => {}
        }
        let target = match &command {
            Command::Remove { instance }
            | Command::Start { instance }
            | Command::StartSilent { instance }
            | Command::ForceStart { instance }
            | Command::Stop { instance }
            | Command::Restart { instance }
            | Command::Reload { instance }
            | Command::Validate { instance }
            | Command::CloneConfig { instance, .. }
            | Command::SetConfig { instance, .. }
            | Command::SaveConfig { instance, .. }
            | Command::SaveRouting { instance, .. }
            | Command::SetLogLevel { instance, .. }
            | Command::PrepareConfig { instance } => Some(instance.clone()),
            _ => None,
        };
        if let Some(name) = target {
            if let Some(path) = self.server_path(&name)? {
                return self
                    .server_command(&name, &path, command, operation_id)
                    .await;
            }
        }
        let is_save_config = matches!(command, Command::SaveConfig { .. });
        let is_save_routing = matches!(command, Command::SaveRouting { .. });
        let action = match command {
            Command::NetworkDiagnostics { .. } | Command::NetworkDiagnosticsBatch { .. } => {
                anyhow::bail!("Network diagnostics must use the background scheduler")
            }
            Command::CancelTask { operation_id } => {
                if let Some(report) = self.diagnostics.cancel(&operation_id).await? {
                    return Ok(ResponseBody::NetworkReport(report));
                }
                let task = self.registry.task(&operation_id)?;
                return Ok(ResponseBody::Cancellation(
                    if matches!(task.state, TaskState::Complete | TaskState::Failed)
                        || self.registry.network_terminal(&operation_id)?
                    {
                        Cancellation::AlreadyFinished(task.message)
                    } else {
                        Cancellation::UnsafeToCancel("This operation may already have external effects. Observe its durable task outcome; stopping observation does not stop any core.".into())
                    },
                ));
            }
            Command::Create {
                name,
                kind: InstanceKind::Server,
            } => {
                validate_name(&name)?;
                self.ensure_unused(&name).await?;
                let path = self.config.config_dir.join(format!("{name}.server.toml"));
                let output = self
                    .server_command_builder()
                    .arg("--init")
                    .arg(&path)
                    .output()
                    .await?;
                check_output(output)?;
                self.registry.add_server(&name, &path)?;
                return Ok(ResponseBody::Done {
                    message: "Server configuration created".into(),
                });
            }
            Command::Add {
                name,
                kind: InstanceKind::Server,
                config,
            } => {
                validate_name(&name)?;
                self.ensure_unused(&name).await?;
                let path = std::fs::canonicalize(config)?;
                self.validate_server(&path, &bounded_text(&path)?).await?;
                self.registry.add_server(&name, &path)?;
                return Ok(ResponseBody::Done {
                    message: "Server registered".into(),
                });
            }
            Command::Create { name, kind } => {
                self.ensure_unused(&name).await?;
                SupervisorCommand::Create {
                    name,
                    kind: model_kind(kind),
                }
            }
            Command::Add { name, kind, config } => {
                self.ensure_unused(&name).await?;
                SupervisorCommand::Add(SupervisedInstance {
                    name,
                    kind: model_kind(kind),
                    config,
                })
            }
            Command::Remove { instance } => SupervisorCommand::Remove(instance),
            Command::Start { instance } => SupervisorCommand::Start(instance),
            Command::StartSilent { instance } => SupervisorCommand::StartSilent(instance),
            Command::ForceStart { instance } => SupervisorCommand::ForceStart(instance),
            Command::Stop { instance } => SupervisorCommand::Stop(instance),
            Command::Restart { instance } => SupervisorCommand::Restart(instance),
            Command::Reload { instance } => SupervisorCommand::Reload(instance),
            Command::Validate { instance } => SupervisorCommand::Validate(instance),
            Command::PrepareConfig { instance } => SupervisorCommand::PrepareConfig(instance),
            Command::Runtime {
                instance,
                command,
                expected_pid,
            } => {
                let command = command.into_core()?;
                // Execute requests may use an already-authorized local service.
                // The actor carries a no-UAC policy through the actual spawn,
                // including a service disappearing during the request.
                if matches!(command, astra_model::runtime::Command::Tun(true)) {
                    let snapshot = self
                        .supervisor()?
                        .enable_tun_without_uac(instance, expected_pid)
                        .await
                        .map_err(|error| crate::error::classified(ErrorCode::RequiresLocalAction, error.context("Target service could not enable TUN without interactive elevation")))?;
                    // A successful service handover returns a new PID. The
                    // actor verified expected_pid before replacing the core.
                    return Ok(ResponseBody::Runtime(RuntimeSnapshot::Client(
                        serde_json::to_value(snapshot)?,
                    )));
                }
                SupervisorCommand::Runtime {
                    name: instance,
                    command,
                    expected_pid,
                }
            }
            Command::UpdateSubscriptions { instance } => {
                SupervisorCommand::UpdateSubscriptions(instance)
            }
            Command::Diagnostics { instance, targets } => {
                if let Some(targets) = targets {
                    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
                    let future = self.supervisor()?.diagnostics(&instance, targets, tx);
                    tokio::pin!(future);
                    let report = loop {
                        tokio::select! {
                            result = &mut future => break result?,
                            Some(event) = rx.recv() => {
                                if let Err(error) = self.registry.event(Some(operation_id), "diagnostics_event", &serde_json::to_string(&event)?) {
                                    eprintln!("Diagnostic progress persistence failed; operation continues: {error:#}");
                                }
                            }
                        }
                    };
                    while let Ok(event) = rx.try_recv() {
                        self.registry.event(
                            Some(operation_id),
                            "diagnostics_event",
                            &serde_json::to_string(&event)?,
                        )?;
                    }
                    return Ok(ResponseBody::Diagnostics(serde_json::to_value(report)?));
                }
                let report = self.supervisor()?.diagnostics_all(&instance).await?;
                return Ok(ResponseBody::Diagnostics(serde_json::to_value(report)?));
            }
            Command::ExplainRoute { instance, request } => {
                let request = astra_model::RouteRequest {
                    target: astra_model::Target {
                        host: request.host,
                        port: request.port,
                    },
                    network: request.network,
                    inbound: request.inbound,
                    destination_ip: request.destination_ip,
                    process: request.process,
                };
                SupervisorCommand::ExplainRoute {
                    name: instance,
                    request,
                }
            }
            Command::SetLogLevel { instance, level } => SupervisorCommand::SetLogLevel {
                name: instance,
                level,
            },
            Command::CloneConfig {
                instance,
                destination,
            } => SupervisorCommand::CloneConfig {
                name: instance,
                destination,
            },
            Command::SetConfig { instance, path } => SupervisorCommand::SetConfig {
                name: instance,
                path,
            },
            Command::SaveConfig {
                instance,
                original,
                text,
            } => SupervisorCommand::Save {
                name: instance,
                original,
                text,
            },
            Command::SaveRouting {
                instance,
                original,
                text,
            } => SupervisorCommand::SaveRouting {
                name: instance,
                original,
                text,
            },
            Command::Shutdown => {
                let mut failures = Vec::new();
                if let Err(error) = self.shutdown_servers().await {
                    failures.push(error.context("servers"));
                }
                let native = match self.supervisor() {
                    Ok(supervisor) => supervisor.shutdown().await.map(|_| ()),
                    Err(error) => Err(error),
                };
                if let Err(error) = native {
                    failures.push(error.context("native instances"));
                }
                if let Some(position) = failures
                    .iter()
                    .position(|error| {
                        matches!(crate::error::code(error), ErrorCode::OutcomeUnknown)
                    })
                    .or_else(|| (!failures.is_empty()).then_some(0))
                {
                    let message = failures
                        .iter()
                        .map(|error| format!("{error:#}"))
                        .collect::<Vec<_>>()
                        .join("; ");
                    return Err(failures
                        .swap_remove(position)
                        .context(format!("Shutdown incomplete: {message}")));
                }
                return Ok(ResponseBody::Done {
                    message: "All instances stopped".into(),
                });
            }
        };
        let response = match self.supervisor()?.execute(action).await {
            Ok(SupervisorResult::Done(message)) => ResponseBody::Done { message },
            Ok(SupervisorResult::Runtime(snapshot)) => {
                ResponseBody::Runtime(RuntimeSnapshot::Client(serde_json::to_value(snapshot)?))
            }
            Ok(SupervisorResult::RouteExplanation(explanation)) => {
                ResponseBody::RouteExplanation(serde_json::to_value(explanation)?)
            }
            Ok(SupervisorResult::Save(mut outcome)) => {
                outcome.operation_id = operation_id.into();
                ResponseBody::SaveOutcome(outcome)
            }
            Ok(SupervisorResult::ElevationOffer(_)) => {
                anyhow::bail!("Unexpected supervisor command response")
            }
            Err(error) if is_save_config || is_save_routing => {
                return Err(crate::save::for_operation(error, operation_id));
            }
            Err(error) => return Err(error),
        };
        Ok(response)
    }
    async fn ensure_unused(&self, name: &str) -> Result<()> {
        validate_name(name)?;
        anyhow::ensure!(
            !self
                .instances()
                .await?
                .iter()
                .any(|i| i.name.eq_ignore_ascii_case(name)),
            crate::error::message(
                astra_ipc::management::v2::ErrorCode::Conflict,
                "Conflict: instance name already exists"
            )
        );
        Ok(())
    }
    async fn server_command(
        &self,
        name: &str,
        path: &Path,
        command: Command,
        operation_id: &str,
    ) -> Result<ResponseBody> {
        let slot = self.server_slot(name);
        if matches!(&command, Command::Remove { .. } | Command::SetConfig { .. }) {
            slot.recover_stale_endpoint()?;
        }
        match command {
            Command::Start { .. } | Command::StartSilent { .. } => {
                self.start_server(name, path).await?
            }
            Command::Stop { .. } => {
                self.stop_server(name).await?;
            }
            Command::Reload { .. } => {
                self.reload_server(name).await?;
            }
            Command::Restart { .. } => {
                self.stop_server(name).await?;
                self.start_server(name, path).await?;
            }
            Command::Validate { .. } => self.validate_server(path, &bounded_text(path)?).await?,
            Command::PrepareConfig { .. } => {
                self.validate_server(path, &bounded_text(path)?).await?;
                return Ok(ResponseBody::Done {
                    // The frontend opens a nonempty prepare result as a new
                    // document. An existing, valid profile is ready to start.
                    message: String::new(),
                });
            }
            Command::SetLogLevel { .. } => {
                anyhow::bail!(crate::error::message(
                    astra_ipc::management::v2::ErrorCode::Unsupported,
                    "Unsupported: server cores do not expose a configurable log capture level"
                ));
            }
            Command::SetConfig { path: new_path, .. } => {
                let new_path = std::fs::canonicalize(new_path)?;
                self.validate_server(&new_path, &bounded_text(&new_path)?)
                    .await?;
                anyhow::ensure!(
                    !slot.endpoint.exists(),
                    "Stop server before changing its configuration binding"
                );
                self.registry.set_server_config(name, &new_path)?;
            }
            Command::SaveConfig { original, text, .. } => {
                let mut outcome = self
                    .save_server_config(name, path, &original, &text)
                    .await
                    .map_err(|error| crate::save::for_operation(error, operation_id))?;
                outcome.operation_id = operation_id.into();
                return Ok(ResponseBody::SaveOutcome(outcome));
            }
            Command::CloneConfig { destination, .. } => {
                use astra_platform::platform::OpenOptionsExt;
                use std::io::Write;
                let text = bounded_text(path)?;
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&destination)?;
                file.write_all(text.as_bytes())?;
                file.sync_all()?;
                return Ok(ResponseBody::Done {
                    message: destination.display().to_string(),
                });
            }
            Command::Remove { .. } => {
                anyhow::ensure!(
                    !slot.endpoint.exists(),
                    "Stop server before removing its registration"
                );
                self.registry.remove_server(name)?;
            }
            _ => anyhow::bail!(crate::error::message(
                ErrorCode::Unsupported,
                "Unsupported server operation"
            )),
        }
        Ok(ResponseBody::Done {
            message: "Server operation completed".into(),
        })
    }
    async fn start_server(&self, name: &str, path: &Path) -> Result<()> {
        let slot = self.server_slot(name);
        slot.recover_stale_endpoint()?;
        anyhow::ensure!(
            !slot.endpoint.exists(),
            "Server endpoint exists; inspect the running instance before starting"
        );
        if let Some(identity) = slot.read_record()? {
            anyhow::ensure!(
                !astra_platform::lifecycle::matches_live(&identity.process)?,
                "Recorded server is still alive; an unresponsive endpoint does not authorize a duplicate start"
            );
        }
        self.validate_server(path, &bounded_text(path)?).await?;
        use astra_platform::platform::OpenOptionsExt;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(astra_platform::log_sessions::new_session(
                &self.config.state_dir,
                &format!("server-{name}"),
            )?)?;
        let mut command = self.server_std_command();
        command
            .arg("--config")
            .arg(path)
            .arg("--control")
            .arg(&slot.endpoint)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        command.env(
            "ASTRA_SERVICE_OWNER",
            serde_json::to_string(&astra_platform::lifecycle::capture(std::process::id())?)?,
        );
        astra_platform::platform::background_command(&mut command, true);
        let mut child = ServerCandidate(Some(command.spawn()?));
        for _ in 0..100 {
            if let Ok(status) = slot
                .call(astra_ipc::management::server::Action::Status)
                .await
            {
                let ready = (|| -> Result<_> {
                    let identity = status
                        .identity
                        .context("Server does not support lifecycle identity")?;
                    anyhow::ensure!(
                        identity.process.pid == child.id()
                            && astra_platform::lifecycle::matches_live(&identity.process)?,
                        "Server identity changed during readiness"
                    );
                    slot.write_record(&identity)?;
                    Ok(identity)
                })();
                let identity = match ready {
                    Ok(identity) => identity,
                    Err(error) => {
                        child.kill_and_wait();
                        return Err(error);
                    }
                };
                if let Err(error) = slot
                    .call(astra_ipc::management::server::Action::CommitService {
                        boot_id: identity.boot_id.clone(),
                    })
                    .await
                {
                    child.kill_and_wait();
                    return Err(error);
                }
                let raw_child = child.0.take().unwrap();
                slot.spawn_exit_reaper(raw_child, identity.boot_id);
                return Ok(());
            }
            if let Some(status) = child.try_wait()? {
                anyhow::bail!("Server exited during startup: {status}");
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        child.kill_and_wait();
        anyhow::bail!(
            "Server did not confirm readiness; candidate stopped, inspect its retained log"
        )
    }
    async fn reload_server(&self, name: &str) -> Result<()> {
        let slot = self.server_slot(name);
        let previous = self.verify_server(name).await?;
        let reply = slot
            .call(astra_ipc::management::server::Action::Reload { path: None })
            .await?;
        let identity = reply.identity.ok_or_else(|| {
            crate::error::message(
                ErrorCode::OutcomeUnknown,
                "Reload response has no lifecycle identity",
            )
        })?;
        anyhow::ensure!(
            identity.boot_id == previous.boot_id && identity.process == previous.process,
            crate::error::message(
                ErrorCode::OutcomeUnknown,
                "Outcome unknown: server identity changed during reload"
            )
        );
        slot.write_record(&identity).map_err(|error| {
            crate::error::classified(
                ErrorCode::OutcomeUnknown,
                error.context("Reload completed but process record checkpoint failed"),
            )
        })?;
        Ok(())
    }
    async fn verify_server(&self, name: &str) -> Result<astra_model::control::Identity> {
        let slot = self.server_slot(name);
        let recorded = slot
            .read_record()?
            .context("Server process record missing")?;
        anyhow::ensure!(
            astra_platform::lifecycle::matches_live(&recorded.process)?,
            "Recorded server process has exited"
        );
        let status = slot
            .call(astra_ipc::management::server::Action::Status)
            .await?;
        let actual = status
            .identity
            .context("Server lifecycle identity unavailable")?;
        anyhow::ensure!(
            actual.boot_id == recorded.boot_id && actual.process == recorded.process,
            "Server boot identity mismatch; operation rejected"
        );
        let path = self
            .server_path(name)?
            .context("Server registration missing")?;
        anyhow::ensure!(
            actual.applied.as_ref().is_some_and(
                |a| std::fs::canonicalize(&a.path).ok() == std::fs::canonicalize(&path).ok()
            ),
            "Server configuration binding mismatch"
        );
        slot.write_record(&actual)?;
        Ok(actual)
    }
    async fn stop_server(&self, name: &str) -> Result<()> {
        let slot = self.server_slot(name);
        match slot.read_record()? {
            Some(identity) => {
                if !astra_platform::lifecycle::matches_live(&identity.process)? {
                    slot.recover_stale_endpoint()?;
                    slot.remove_record()?;
                    return Ok(());
                }
            }
            None if !slot.endpoint.exists() => return Ok(()),
            None => {}
        }
        let identity = self.verify_server(name).await?;
        slot.call(astra_ipc::management::server::Action::StopIdentified {
            boot_id: identity.boot_id.clone(),
            force: false,
        })
        .await?;
        let stopped =
            ServerSlot::wait_exit(&identity.process, std::time::Duration::from_secs(30)).await;
        if let Ok(result) = &stopped {
            result
                .as_ref()
                .map_err(|error| anyhow::anyhow!("Could not observe server exit: {error}"))?;
        }
        if stopped.is_err() {
            slot.call(astra_ipc::management::server::Action::StopIdentified {
                boot_id: identity.boot_id,
                force: true,
            })
            .await?;
            ServerSlot::wait_exit(&identity.process, std::time::Duration::from_secs(5)).await??;
        }
        slot.recover_stale_endpoint()?;
        slot.remove_record()?;
        Ok(())
    }
    pub(crate) async fn shutdown_servers(&self) -> Result<()> {
        let names = self.servers()?;
        let results = futures_util::future::join_all(
            names
                .iter()
                .map(|(name, _)| async move { (name, self.stop_server(name).await) }),
        )
        .await;
        let errors: Vec<_> = results
            .into_iter()
            .filter_map(|(name, result)| result.err().map(|error| format!("{name}: {error:#}")))
            .collect();
        anyhow::ensure!(
            errors.is_empty(),
            "Server shutdown incomplete: {}",
            errors.join("; ")
        );
        Ok(())
    }
    async fn validate_server(&self, path: &Path, text: &str) -> Result<()> {
        let mut child = self
            .server_command_builder()
            .arg("--check-stdin")
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        child
            .stdin
            .take()
            .context("validation stdin")?
            .write_all(text.as_bytes())
            .await?;
        let output =
            tokio::time::timeout(std::time::Duration::from_secs(30), child.wait_with_output())
                .await??;
        check_output(output)
    }
    async fn save_server_config(
        &self,
        instance: &str,
        path: &Path,
        original: &str,
        text: &str,
    ) -> Result<SaveOutcome> {
        anyhow::ensure!(
            text.len() <= 480 * 1024,
            crate::error::message(ErrorCode::InvalidRequest, "Configuration exceeds 480 KiB")
        );
        anyhow::ensure!(
            bounded_text(path)? == original,
            crate::error::message(
                ErrorCode::Conflict,
                "Conflict: source configuration changed"
            )
        );
        astra_model::config::validate_core_text(astra_model::CoreKind::Server, text)?;
        self.validate_server(path, text).await?;
        anyhow::ensure!(
            bounded_text(path)? == original,
            crate::error::message(
                ErrorCode::Conflict,
                "Conflict: source changed during validation"
            )
        );
        let slot = self.server_slot(instance);
        if slot.endpoint.exists() {
            self.verify_server(instance).await?;
        }
        let backups = self.config.state_dir.join("backups");
        crate::private_dir(&backups)?;
        crate::atomic_write(
            &backups.join(format!("{instance}.server.toml.bak")),
            original.as_bytes(),
        )?;
        crate::atomic_write(path, text.as_bytes())?;
        let running = slot.endpoint.exists();
        if running {
            if let Err(error) = self.reload_server(instance).await {
                if let Err(restore) = crate::atomic_write(path, original.as_bytes()) {
                    return Err(crate::save::failed(
                        SaveState::RecoveryFailed,
                        None,
                        None,
                        format!("Server reload failed: {error:#}; restoring source failed: {restore:#}; backup retained"),
                    ));
                }
                if let Err(restore) = self.reload_server(instance).await {
                    return Err(crate::save::failed(
                        SaveState::OutcomeUnknown,
                        Some(false),
                        None,
                        format!("Server reload failed: {error:#}; source restored but runtime could not be confirmed: {restore:#}"),
                    ));
                }
                let mut failure = crate::save::outcome(
                    SaveState::Restored,
                    Some(false),
                    Some(false),
                    format!(
                        "Server reload failed: {error:#}; previous source and runtime restored"
                    ),
                );
                failure.recovery = Some("Previous source and runtime confirmed".into());
                return Err(crate::save::SaveFailure {
                    outcome: failure,
                    source: None,
                }
                .into());
            }
        }
        Ok(crate::save::outcome(
            if running {
                SaveState::Applied
            } else {
                SaveState::NextStart
            },
            Some(true),
            Some(running),
            if running {
                "Server configuration saved and applied"
            } else {
                "Server configuration saved; applies on next start"
            },
        ))
    }
}
fn model_kind(kind: InstanceKind) -> astra_model::CoreKind {
    match kind {
        InstanceKind::Core => astra_model::CoreKind::Core,
        InstanceKind::Server => astra_model::CoreKind::Server,
    }
}
pub(crate) fn bounded_text(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(480 * 1024 + 1)
        .read_to_string(&mut text)?;
    anyhow::ensure!(
        text.len() <= 480 * 1024,
        crate::error::message(ErrorCode::InvalidRequest, "Configuration exceeds 480 KiB")
    );
    Ok(text)
}
fn check_output(output: std::process::Output) -> Result<()> {
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[cfg(test)]
#[path = "test/network_agent_test.rs"]
mod network_tests;

#[cfg(test)]
#[path = "test/network_state_test.rs"]
mod network_state_tests;
