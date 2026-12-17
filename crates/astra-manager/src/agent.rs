use crate::manager::{
    validate_name, InstanceSupervisor, SupervisedInstance, SupervisorCommand, SupervisorResult,
};
use crate::registry;
use anyhow::{Context, Result};
use astra_ipc::management::{config::ManagerConfig, v2::*};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Mutex as AsyncMutex;
mod core_network;
mod dual_exit;
mod logs;
mod network_batch;
#[cfg(test)]
#[path = "test/agent_test.rs"]
mod tests;

#[derive(Debug, Clone)]
pub struct AgentIdentity {
    pub id: String,
    pub boot_id: String,
}

fn program_info() -> ProgramInfo {
    use astra_platform::program_info::FeatureSupport as Feature;
    ProgramInfo::collect(
        astra_platform::build_info!(),
        vec![
            Feature::new(
                "instances",
                "Instance management",
                true,
                "Manage client core instances; core binaries are installed separately.",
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
    pub identity: AgentIdentity,
    pub(crate) registry: crate::registry::Registry,
    mutation: AsyncMutex<()>,
    diagnostics: Arc<crate::network::Scheduler>,
    network_state: astra_platform::network_snapshot::Sampler,
    capacity: tokio::sync::Semaphore,
    native: std::sync::OnceLock<InstanceSupervisor>,
    uncertain: std::sync::Mutex<std::collections::HashMap<String, Task>>,
    dual_exit: dual_exit::DualExitCache,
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
        let identity = AgentIdentity {
            id: config.agent.id.clone(),
            boot_id: uuid::Uuid::new_v4().to_string(),
        };
        let registry =
            crate::registry::Registry::open(&config.state_dir, config.limits.event_buffer)?;
        let capacity = tokio::sync::Semaphore::new(config.limits.concurrent_tasks.max(1));
        let diagnostics = crate::network::Scheduler::new(registry.clone());
        Ok(Arc::new(Self {
            config,
            identity,
            registry,
            mutation: AsyncMutex::new(()),
            diagnostics,
            network_state: Default::default(),
            capacity,
            native: std::sync::OnceLock::new(),
            uncertain: Default::default(),
            dual_exit: Default::default(),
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
    pub(crate) fn subscribe_events(&self) -> tokio::sync::watch::Receiver<u64> {
        self.registry.subscribe_events()
    }
    pub(crate) async fn instances_json(&self) -> Result<String> {
        let items = self.instances().await?;
        Ok(serde_json::to_string(&items)?)
    }
    pub async fn handle(&self, request: Request) -> Response {
        // Keep the dispatch state out of callers such as the reconnect handshake.
        // Windows' 1 MiB main stack otherwise overflows when nested futures poll.
        Box::pin(self.handle_inner(request)).await
    }
    async fn handle_inner(&self, request: Request) -> Response {
        let id = request.id.clone();
        if request.version != VERSION {
            return Response::error(
                id,
                ErrorCode::VersionMismatch,
                format!("management protocol v{VERSION} required"),
            );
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
        // WaitElevation and CancelElevation synchronize via Hub::elevations + watch
        // channel and the supervisor actor queue; handle them before acquiring the
        // global mutation lock so waiting up to 150s for elevation never blocks
        // CancelElevation or unrelated mutations.
        match command {
            LocalCommand::WaitElevation { instance, ticket } => {
                let name = self.registry.resolve(&instance)?;
                let snapshot = self.supervisor()?.wait_elevation(&name, &ticket).await?;
                Ok(ResponseBody::Local(serde_json::to_value(snapshot)?))
            }
            LocalCommand::CancelElevation { instance, ticket } => {
                let name = self.registry.resolve(&instance)?;
                let value = match self
                    .supervisor()?
                    .execute(SupervisorCommand::CancelElevation { name, ticket })
                    .await?
                {
                    SupervisorResult::Done(message) => serde_json::Value::String(message),
                    _ => anyhow::bail!("Unexpected local supervisor response"),
                };
                Ok(ResponseBody::Local(value))
            }
            other => {
                let _serial = self.mutation.lock().await;
                let command = match other {
                    LocalCommand::PrepareElevation {
                        instance,
                        expected_pid,
                    } => SupervisorCommand::PrepareElevation {
                        name: self.registry.resolve(&instance)?,
                        expected_pid,
                    },
                    LocalCommand::EnableTun {
                        instance,
                        expected_pid,
                    } => SupervisorCommand::Runtime {
                        name: self.registry.resolve(&instance)?,
                        command: astra_model::runtime::Command::Tun(true),
                        expected_pid,
                    },
                    LocalCommand::WaitElevation { .. } | LocalCommand::CancelElevation { .. } => {
                        unreachable!()
                    }
                };
                let value = match self.supervisor()?.execute(command).await? {
                    SupervisorResult::ElevationOffer(value) => value,
                    SupervisorResult::Runtime(snapshot) => serde_json::to_value(snapshot)?,
                    SupervisorResult::Done(message) => serde_json::Value::String(message),
                    _ => anyhow::bail!("Unexpected local supervisor response"),
                };
                Ok(ResponseBody::Local(value))
            }
        }
    }
    async fn query(&self, mut query: Query) -> Result<ResponseBody> {
        match &mut query {
            Query::NetworkCore { instance }
            | Query::Document { instance }
            | Query::RoutingDocument { instance }
            | Query::NodeSources { instance }
            | Query::NodesDocument { instance, .. }
            | Query::NodeTags { instance }
            | Query::SubscriptionNodes { instance }
            | Query::DiagnosticTargets { instance }
            | Query::ExitProbe { instance, .. }
            | Query::LogLevel { instance }
            | Query::InspectProfile { instance }
            | Query::ConfigHistory { instance }
            | Query::Health { instance }
            | Query::DualExitProbe { instance, .. } => {
                *instance = self.registry.resolve(instance)?;
            }
            _ => {}
        }
        Ok(match query {
            Query::NetworkCore { instance } => {
                ResponseBody::NetworkCore(self.network_core(instance).await?)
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
                ResponseBody::NetworkReport(self.registry.network_report(&operation_id, cursor)?)
            }
            Query::Hello => ResponseBody::Hello(Hello {
                version: VERSION,
                role: "agent".into(),
                epoch: self.identity.boot_id.clone(),
                build_id: env!("CARGO_PKG_VERSION").into(),
            }),
            Query::ProgramInfo => ResponseBody::ProgramInfo(program_info()),
            Query::Instances => ResponseBody::Instances(self.instances().await?),
            Query::Document { instance } => ResponseBody::Document(self.document(&instance).await?),
            Query::RoutingDocument { instance } => {
                ResponseBody::Document(self.routing_document(&instance).await?)
            }
            Query::NodeSources { instance } => {
                ResponseBody::NodeSources(self.supervisor()?.node_sources(&instance).await?)
            }
            Query::NodesDocument { instance, path } => ResponseBody::NodesDocument(
                self.supervisor()?.nodes_document(&instance, path).await?,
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
                ResponseBody::LogLevel(self.supervisor()?.log_level(&instance).await?)
            }
            Query::StoragePaths => ResponseBody::StoragePaths(StoragePaths {
                config: self.config.config_dir.clone(),
                state: self.config.state_dir.clone(),
            }),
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
            Query::Events { cursor, wait_ms } => {
                ResponseBody::Events(self.events_long_poll(cursor, wait_ms).await?)
            }
            Query::InspectProfile { instance } => {
                match self
                    .supervisor()?
                    .execute(SupervisorCommand::InspectProfile(instance))
                    .await?
                {
                    SupervisorResult::ProfileInspection(inspection) => {
                        ResponseBody::ProfileInspection(inspection)
                    }
                    _ => anyhow::bail!("Unexpected supervisor inspect response"),
                }
            }
            Query::PreviewImport { source } => {
                ResponseBody::ImportPreview(crate::manager::import::preview_import(source).await?)
            }
            Query::ConfigHistory { instance } => {
                match self
                    .supervisor()?
                    .execute(SupervisorCommand::ConfigHistory(instance))
                    .await?
                {
                    SupervisorResult::ConfigHistory(history) => ResponseBody::ConfigHistory(history),
                    _ => anyhow::bail!("Unexpected supervisor history response"),
                }
            }
            Query::Health { instance } => {
                match self
                    .supervisor()?
                    .execute(SupervisorCommand::Health(instance))
                    .await?
                {
                    SupervisorResult::Health(report) => ResponseBody::Health(report),
                    _ => anyhow::bail!("Unexpected supervisor health response"),
                }
            }
            Query::DualExitProbe {
                instance,
                force_refresh,
            } => {
                let status = self
                    .dual_exit_probe_arc(instance, force_refresh)
                    .await?;
                ResponseBody::DualExitProbe(status)
            }
            Query::LogChunk {
                source,
                session,
                cursor,
                limit_bytes,
                filter,
            } => {
                let state_dir = self.config.state_dir.clone();
                let registry = self.registry.clone();
                let reply = tokio::task::spawn_blocking(move || {
                    logs::read_log_chunk(
                        &state_dir,
                        &registry,
                        &source,
                        session.as_deref(),
                        cursor,
                        limit_bytes,
                        filter.as_deref(),
                    )
                })
                .await??;
                ResponseBody::LogChunk(reply)
            }
        })
    }
    async fn events_long_poll(&self, cursor: u64, wait_ms: u64) -> Result<EventBatch> {
        let wait = std::time::Duration::from_millis(wait_ms.min(30_000));
        let mut rx = self.registry.subscribe_events();
        let batch = self.registry.events(cursor, 128)?;
        if !batch.events.is_empty() || batch.resync_required || wait.is_zero() {
            return Ok(batch);
        }
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return self.registry.events(cursor, 128);
            }
            match tokio::time::timeout(remaining, rx.changed()).await {
                Ok(Ok(())) => {
                    let _ = rx.borrow_and_update();
                    let batch = self.registry.events(cursor, 128)?;
                    if !batch.events.is_empty() || batch.resync_required {
                        return Ok(batch);
                    }
                }
                Ok(Err(_)) | Err(_) => return self.registry.events(cursor, 128),
            }
        }
    }
    async fn dual_exit_probe_arc(
        &self,
        instance: String,
        force_refresh: bool,
    ) -> Result<DualExitStatus> {
        let instance = self.registry.resolve(&instance)?;
        let stored = self.registry.instance(&instance)?;
        let socket = self.config.state_dir.join(format!("{instance}.sock"));
        let (outbound, interface) =
            dual_exit::resolve_probe_target_pub(&socket, &stored.config).await;
        self.dual_exit
            .probe(
                self.supervisor()?.clone(),
                self.registry.clone(),
                instance,
                outbound,
                interface,
                force_refresh,
            )
            .await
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
                    "subscriptions".into(),
                    "nodes".into(),
                ];
                if r.details.runtime_supported {
                    capabilities.push("runtime".into());
                }
                if r.details.diagnostics_supported {
                    capabilities.push("diagnostics".into());
                }
                if r.details.explanation_supported {
                    capabilities.push("explain_route".into());
                }
                Instance {
                    details: Some(r.details),
                    changed: r.changed,
                    id: r.instance.name.clone(),
                    name: r.instance.name,
                    config: r.instance.config,
                    pid: r.pid,
                    state: r.state,
                    uptime_secs: r.uptime,
                    capabilities,
                }
            })
            .collect();
        for row in &mut rows {
            row.id = self.registry.identity(&row.name)?;
        }
        Ok(rows)
    }
    async fn document(&self, name: &str) -> Result<Document> {
        let resolved = self.registry.resolve(name)?;
        let name = resolved.as_str();
        let row = self
            .supervisor()?
            .list()
            .await?
            .into_iter()
            .find(|r| r.instance.name == name)
            .ok_or_else(|| crate::error::message(ErrorCode::NotFound, "instance not found"))?;
        let path = std::fs::canonicalize(row.instance.config)?;
        let text = bounded_text(&path)?;
        Ok(Document {
            instance: self.registry.identity(name)?,
            path,
            revision: registry::revision(&text),
            text,
        })
    }
    async fn routing_document(&self, name: &str) -> Result<Document> {
        let resolved = self.registry.resolve(name)?;
        let name = resolved.as_str();
        let row = self
            .supervisor()?
            .list()
            .await?
            .into_iter()
            .find(|r| r.instance.name == name)
            .ok_or_else(|| crate::error::message(ErrorCode::NotFound, "instance not found"))?;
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
                        if let Some(event)=event{if let Err(error)=self.registry.emit_event(Some(&id),&event.phase,&event.detail, Some(EventPayload::TaskProgress { operation_id: id.clone(), message: format!("{}: {}", event.phase, event.detail) })) {eprintln!("Operation {id} progress persistence failed; execution continues: {error:#}");}}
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
            if let Err(error) = self.registry.emit_event(
                Some(&id),
                &event.phase,
                &event.detail,
                Some(EventPayload::TaskProgress {
                    operation_id: id.clone(),
                    message: format!("{}: {}", event.phase, event.detail),
                }),
            ) {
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
            | Command::UpdateSubscriptions { instance }
            | Command::Diagnostics { instance, .. }
            | Command::SetLogLevel { instance, .. }
            | Command::CloneConfig { instance, .. }
            | Command::SetConfig { instance, .. }
            | Command::SaveConfig { instance, .. }
            | Command::SaveRouting { instance, .. }
            | Command::SaveNodes { instance, .. }
            | Command::SaveBundle { instance, .. }
            | Command::Connect { instance, .. }
            | Command::Disconnect { instance }
            | Command::ActivateProfile { instance, .. }
            | Command::SetAutoStart { instance, .. }
            | Command::Import { instance, .. }
            | Command::AddRule { instance, .. }
            | Command::MoveRule { instance, .. }
            | Command::UpdateRule { instance, .. }
            | Command::DeleteRule { instance, .. }
            | Command::DryRunSave { instance, .. }
            | Command::Rollback { instance, .. }
            | Command::ApplyFix { instance, .. } => {
                *instance = self.registry.resolve(instance)?;
            }
            _ => {}
        }
        let is_save = matches!(
            command,
            Command::SaveConfig { .. }
                | Command::SaveRouting { .. }
                | Command::SaveNodes { .. }
                | Command::SaveBundle { .. }
                | Command::AddRule { .. }
                | Command::MoveRule { .. }
                | Command::UpdateRule { .. }
                | Command::DeleteRule { .. }
                | Command::Rollback { .. }
                | Command::ApplyFix { .. }
        );
        let synced_sub_instance = match &command {
            Command::UpdateSubscriptions { instance } => Some(instance.clone()),
            _ => None,
        };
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
            Command::Create { name } => {
                self.ensure_unused(&name).await?;
                SupervisorCommand::Create { name }
            }
            Command::Add { name, config } => {
                self.ensure_unused(&name).await?;
                SupervisorCommand::Add(SupervisedInstance { name, config })
            }
            Command::Remove { instance } => SupervisorCommand::Remove(instance),
            Command::Start { instance } => SupervisorCommand::Start(instance),
            Command::StartSilent { instance } => SupervisorCommand::StartSilent(instance),
            Command::ForceStart { instance } => SupervisorCommand::ForceStart(instance),
            Command::Stop { instance } => SupervisorCommand::Stop(instance),
            Command::Restart { instance } => SupervisorCommand::Restart(instance),
            Command::Reload { instance } => SupervisorCommand::Reload(instance),
            Command::Validate { instance } => SupervisorCommand::Validate(instance),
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
            Command::SaveNodes {
                instance,
                path,
                original,
                text,
            } => SupervisorCommand::SaveNodes {
                name: instance,
                path,
                original,
                text,
            },
            Command::SaveBundle { instance, files } => SupervisorCommand::SaveBundle {
                name: instance,
                files,
            },
            Command::Connect {
                instance,
                takeover,
                force,
            } => SupervisorCommand::Connect {
                name: instance,
                takeover,
                force,
            },
            Command::Disconnect { instance } => SupervisorCommand::Disconnect(instance),
            Command::ActivateProfile { instance, force } => SupervisorCommand::ActivateProfile {
                name: instance,
                force,
            },
            Command::SetAutoStart { instance, enabled } => SupervisorCommand::SetAutoStart {
                name: instance,
                enabled,
            },
            Command::Import {
                instance,
                source,
                activate,
            } => SupervisorCommand::Import {
                name: instance,
                source,
                activate,
            },
            Command::AddRule {
                instance,
                rule,
                position,
            } => SupervisorCommand::AddRule {
                name: instance,
                rule,
                position,
            },
            Command::MoveRule {
                instance,
                from_index,
                to_index,
            } => SupervisorCommand::MoveRule {
                name: instance,
                from_index,
                to_index,
            },
            Command::UpdateRule {
                instance,
                index,
                rule,
            } => SupervisorCommand::UpdateRule {
                name: instance,
                index,
                rule,
            },
            Command::DeleteRule { instance, index } => SupervisorCommand::DeleteRule {
                name: instance,
                index,
            },
            Command::DryRunSave { instance, files } => SupervisorCommand::DryRunSave {
                name: instance,
                files,
            },
            Command::Rollback { instance, revision } => SupervisorCommand::Rollback {
                name: instance,
                revision,
            },
            Command::ApplyFix { instance, fix_id } => SupervisorCommand::ApplyFix {
                name: instance,
                fix_id,
            },
            Command::ClearLatch => {
                let cleared = self.diagnostics.clear_latch();
                return Ok(ResponseBody::Done {
                    message: if cleared.is_some() {
                        "Diagnostic cleanup latch cleared".into()
                    } else {
                        "No diagnostic cleanup latch active".into()
                    },
                });
            }
            Command::Shutdown => {
                let native = match self.supervisor() {
                    Ok(supervisor) => supervisor.shutdown().await.map(|_| ()),
                    Err(error) => Err(error),
                };
                if let Err(error) = native {
                    return Err(error.context("Shutdown incomplete: native instances"));
                }
                return Ok(ResponseBody::Done {
                    message: "All instances stopped".into(),
                });
            }
        };
        let response = match self.supervisor()?.execute(action).await {
            Ok(SupervisorResult::Done(message)) => {
                if let Some(sub_instance) = synced_sub_instance {
                    let count = self
                        .supervisor()?
                        .subscription_nodes(&sub_instance)
                        .await
                        .map(|m| m.values().map(|v| v.tags.len()).sum())
                        .unwrap_or(0);
                    let _ = self.registry.emit_event(
                        Some(operation_id),
                        "subscription_synced",
                        &format!("Subscriptions updated for {sub_instance}"),
                        Some(EventPayload::SubscriptionSynced {
                            instance: sub_instance,
                            count,
                        }),
                    );
                }
                ResponseBody::Done { message }
            }
            Ok(SupervisorResult::Start(outcome)) => ResponseBody::StartOutcome(outcome),
            Ok(SupervisorResult::Save(mut outcome)) => {
                outcome.operation_id = operation_id.into();
                ResponseBody::SaveOutcome(outcome)
            }
            Ok(SupervisorResult::Import(outcome)) => ResponseBody::ImportOutcome(outcome),
            Ok(SupervisorResult::DryRun(outcome)) => ResponseBody::DryRunOutcome(outcome),
            Ok(SupervisorResult::ProfileInspection(inspection)) => {
                ResponseBody::ProfileInspection(inspection)
            }
            Ok(SupervisorResult::ConfigHistory(history)) => ResponseBody::ConfigHistory(history),
            Ok(SupervisorResult::Health(health)) => ResponseBody::Health(health),
            Ok(SupervisorResult::Runtime(_) | SupervisorResult::ElevationOffer(_)) => {
                anyhow::bail!("Unexpected supervisor command response")
            }
            Err(error) if is_save => {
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

#[cfg(test)]
#[path = "test/network_agent_test.rs"]
mod network_tests;

#[cfg(test)]
#[path = "test/network_state_test.rs"]
mod network_state_tests;

#[cfg(test)]
#[path = "test/v8_features_test.rs"]
mod v8_features_tests;
