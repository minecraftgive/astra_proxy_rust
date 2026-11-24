//! A serialized mutation actor with fast non-blocking reads and background status polling.
use super::*;
mod group_diagnostic;
use astra_ipc::progress;
use astra_management::updates::{UpdateInstance, UpdateStatus};
use futures_util::{stream, StreamExt};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use tokio::sync::{mpsc, oneshot, watch, Semaphore};

struct AbortTasks(Vec<tokio::task::AbortHandle>);
impl Drop for AbortTasks {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

#[derive(Clone)]
struct Route {
    instance: SupervisedInstance,
    pid: Option<u32>,
    socket: PathBuf,
}
#[derive(Clone)]
struct Base {
    generation: u64,
    rows: Vec<SupervisedRow>,
    routes: HashMap<String, Route>,
    registry: Registry,
    levels: HashMap<String, LogLevel>,
}
pub(super) struct Hub {
    runtime_dir: PathBuf,
    network_scheduler: std::sync::OnceLock<Arc<crate::network::Scheduler>>,
    home: PathBuf,
    config: PathBuf,
    bin: PathBuf,
    store: crate::database::Database,
    base: watch::Sender<Base>,
    list: watch::Sender<Vec<SupervisedRow>>,
    updates: watch::Sender<UpdateStatus>,
    generation: AtomicU64,
    log: Arc<crate::tui_log::Log>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    elevations: std::sync::Mutex<HashMap<String, ElevationSlot>>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct ElevationSlot {
    ticket: String,
    updates: watch::Sender<Option<super::elevation::Outcome>>,
    started: std::time::Instant,
}
impl Hub {
    fn new(manager: &Manager) -> Result<Arc<Self>> {
        let initial = Base {
            generation: 0,
            rows: Vec::new(),
            routes: HashMap::new(),
            registry: Registry::default(),
            levels: HashMap::new(),
        };
        let hub = Arc::new(Self {
            runtime_dir: manager.runtime_dir.clone(),
            network_scheduler: Default::default(),
            home: manager.home.clone(),
            config: manager.config_home.clone(),
            bin: manager.bin.clone(),
            store: manager.store.clone(),
            base: watch::channel(initial).0,
            list: watch::channel(Vec::new()).0,
            updates: watch::channel(manager.cached_update_status()).0,
            generation: AtomicU64::new(0),
            log: Arc::new(crate::tui_log::Log::session(&manager.home, "tui")?),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            elevations: std::sync::Mutex::new(HashMap::new()),
        });
        hub.publish(manager);
        Ok(hub)
    }
    fn spawn_legacy<T, F>(self: &Arc<Self>, work: F) -> tokio::task::JoinHandle<Result<T>>
    where
        T: Send + 'static,
        F: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        let hub = self.clone();
        tokio::spawn(async move {
            let owner = hub.network_scheduler.get();
            let _permit = match owner {
                Some(owner) => Some(owner.legacy_permit().await?),
                None => None,
            };
            let result = work.await;
            if let Some(owner) = owner {
                owner.record_legacy_cleanup(&result);
            }
            result
        })
    }
    pub(super) fn publish(&self, manager: &Manager) {
        let previous = self.list.borrow().clone();
        let mut rows = Vec::with_capacity(manager.registry.instances.len());
        let mut routes = HashMap::new();
        for instance in &manager.registry.instances {
            let run = manager.running.get(&instance.name);
            let pid = run.and_then(|r| r.child.id());
            routes.insert(
                instance.name.clone(),
                Route {
                    instance: instance.clone(),
                    pid,
                    socket: manager.socket(&instance.name),
                },
            );
            rows.push(SupervisedRow {
                instance: instance.clone(),
                pid,
                state: if pid.is_some() {
                    "Running".into()
                } else {
                    manager
                        .exits
                        .get(&instance.name)
                        .cloned()
                        .unwrap_or_else(|| "Stopped".into())
                },
                uptime: previous
                    .iter()
                    .find(|r| r.instance.name == instance.name && r.pid == pid)
                    .map_or(0, |r| r.uptime),
                changed: run.is_some_and(|r| {
                    read_config(&instance.config).is_ok_and(|s| s != r.config)
                        || instance.config != r.config_path
                }),
                details: manager.details(instance),
            });
        }
        self.base.send_replace(Base {
            generation: self.generation.fetch_add(1, Ordering::Relaxed) + 1,
            rows: rows.clone(),
            routes,
            registry: manager.registry.clone(),
            levels: manager.runtime.log_levels.clone(),
        });
        self.list.send_replace(rows);
        self.publish_updates(manager.cached_update_status());
    }
    pub(super) fn publish_updates(&self, mut status: UpdateStatus) {
        // Runtime observations are published independently of the mutation actor.
        let routes = self.base.borrow().routes.clone();
        self.updates.send_modify(|current| {
            status.instances = routes
                .iter()
                .filter(|(_, route)| route.instance.kind == CoreKind::Proxy && route.pid.is_some())
                .map(|(name, route)| {
                    (
                        name.clone(),
                        current
                            .instances
                            .get(name)
                            .filter(|instance| instance.pid == route.pid)
                            .cloned()
                            .unwrap_or_else(|| UpdateInstance {
                                pid: route.pid,
                                error: Some("Waiting for network host status".into()),
                                ..Default::default()
                            }),
                    )
                })
                .collect();
            status.observed_at_ms = current.observed_at_ms;
            apply_instance_gate(&mut status);
            *current = status.clone();
        });
    }
    pub(super) fn update_status_snapshot(&self) -> UpdateStatus {
        self.updates.borrow().clone()
    }
    fn reader(&self) -> Manager {
        let base = self.base.borrow();
        Manager {
            runtime_dir: self.runtime_dir.clone(),
            updates: Default::default(),
            home: self.home.clone(),
            config_home: self.config.clone(),
            bin: self.bin.clone(),
            store: self.store.clone(),
            registry: base.registry.clone(),
            runtime: RuntimeState {
                log_levels: base.levels.clone(),
            },
            running: HashMap::new(),
            blocked: HashMap::new(),
            exits: HashMap::new(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            elevations: HashMap::new(),
            elevation_events: None,
            publisher: None,
        }
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) fn begin_elevation(&self, name: &str, ticket: &str) {
        let mut elevations = self.elevations.lock().unwrap();
        let now = std::time::Instant::now();
        elevations.retain(|_, slot| now.duration_since(slot.started) < Duration::from_secs(600));
        elevations.insert(
            name.to_owned(),
            ElevationSlot {
                ticket: ticket.to_owned(),
                updates: watch::channel(None).0,
                started: now,
            },
        );
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) fn finish_elevation(
        &self,
        name: &str,
        ticket: &str,
        outcome: super::elevation::Outcome,
    ) {
        let mut elevations = self.elevations.lock().unwrap();
        if let Some(slot) = elevations.get_mut(name) {
            if astra_platform::unix_handoff::ticket_eq(&slot.ticket, ticket) {
                slot.updates.send_replace(Some(outcome));
            }
            return;
        }
        elevations.insert(
            name.to_owned(),
            ElevationSlot {
                ticket: ticket.to_owned(),
                updates: watch::channel(Some(outcome)).0,
                started: std::time::Instant::now(),
            },
        );
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn wait_elevation(
        &self,
        name: &str,
        ticket: &str,
    ) -> Result<watch::Receiver<Option<super::elevation::Outcome>>> {
        let elevations = self.elevations.lock().unwrap();
        let slot = elevations.get(name).context("Unknown elevation request")?;
        anyhow::ensure!(
            astra_platform::unix_handoff::ticket_eq(&slot.ticket, ticket),
            "Elevation request changed"
        );
        Ok(slot.updates.subscribe())
    }
    fn route(&self, name: &str) -> Result<Route> {
        self.base.borrow().routes.get(name).cloned().ok_or_else(|| {
            crate::error::message(
                astra_management::v2::ErrorCode::NotFound,
                "Unknown instance",
            )
        })
    }
    fn plan(&self, name: &str) -> Result<DiagnosticPlan> {
        let route = self.route(name)?;
        anyhow::ensure!(
            route.instance.kind == CoreKind::Proxy,
            "Select a proxy instance for diagnostics"
        );
        Ok(DiagnosticPlan {
            runtime_dir: self.runtime_dir.clone(),
            log_path: astra_platform::log_sessions::latest_or_new(&self.home, name)?,
            executable: self.bin.join(CoreKind::Proxy.binary()),
            config_path: route.instance.config.clone(),
            text: if route.pid.is_some() {
                String::new()
            } else {
                read_config(&route.instance.config)?
            },
            running: route.pid.is_some(),
            control: route.pid.map(|pid| (route.socket, Some(pid))),
        })
    }
}

struct Work {
    command: SupervisorCommand,
    // Internal dispatch policy, never accepted from the wire. Execute clients
    // can use a registered privilege service but cannot request UAC.
    allow_runtime_uac: bool,
    reply: oneshot::Sender<Result<SupervisorResult>>,
    progress: progress::Sender,
}

fn apply_instance_gate(status: &mut UpdateStatus) {
    let capabilities = &mut status.capabilities;
    let reason = if !capabilities.experimental_enabled {
        Some("Online activation is disabled in this host session")
    } else if !capabilities.ordinary_user {
        Some("Online activation requires an ordinary-user manager")
    } else if capabilities.operation_running || capabilities.recovery_operation_id.is_some() {
        Some("An update is running or requires recovery")
    } else if status
        .instances
        .values()
        .any(|instance| !instance.reachable)
    {
        Some("A running instance is legacy or unavailable")
    } else if status.instances.values().any(|instance| {
        instance.status.as_ref().is_none_or(|s| {
            s.get("boot_id")
                .and_then(|v| v.as_str())
                .is_none_or(str::is_empty)
        })
    }) {
        Some("A network host does not support recoverable update identities")
    } else if status.instances.values().any(|instance| {
        instance.status.as_ref().is_some_and(|s| {
            s.get("paused").and_then(|v| v.as_bool()) == Some(true)
                || s.get("busy").and_then(|v| v.as_bool()) == Some(true)
                || s.get("generations")
                    .and_then(|v| v.as_array())
                    .is_some_and(|items| {
                        items
                            .iter()
                            .any(|g| g.get("prepared").and_then(|v| v.as_bool()) == Some(true))
                    })
        })
    }) {
        Some("A network host is paused or preparing a generation")
    } else {
        None
    };
    capabilities.activation_allowed = reason.is_none();
    capabilities.activation_blocked_reason = reason.map(str::to_owned);
}

#[derive(Clone)]
pub(crate) struct InstanceSupervisor {
    hub: Arc<Hub>,
    sender: mpsc::Sender<Work>,
    stopped: mpsc::Sender<()>,
    diagnostics: Arc<Semaphore>,
    probes: super::probes::Probes,
}

impl InstanceSupervisor {
    pub(crate) fn attach_network_scheduler(
        &self,
        scheduler: Arc<crate::network::Scheduler>,
    ) -> Result<()> {
        self.hub
            .network_scheduler
            .set(scheduler)
            .map_err(|_| anyhow::anyhow!("Diagnostic scheduler already attached"))
    }
    /// The background diagnostic scheduler owns concurrency and cancellation.
    pub(crate) async fn network_diagnostic(
        &self,
        name: &str,
        request: astra_model::nettool::DetailedRequest,
        output: mpsc::Sender<astra_model::nettool::Event>,
        cancel: watch::Receiver<bool>,
    ) -> Result<()> {
        self.hub
            .plan(name)?
            .network_diagnostic(request, output, cancel)
            .await
    }

    /// One header exit probe; `keep_alive` keeps the probe core loaded between rounds.
    pub(crate) async fn exit_probe(
        &self,
        name: &str,
        request: astra_model::diagnostics::ProbeRequest,
        keep_alive: Option<Duration>,
    ) -> Result<astra_model::diagnostics::Probe> {
        let plan = self.hub.plan(name)?;
        let probes = self.probes.clone();
        let name = name.to_owned();
        // Agent NAT exclusivity includes loaded probe cores; do not retain an
        // idle core that could perform profile background work outside its slot.
        let keep_alive = if self.hub.network_scheduler.get().is_some() {
            None
        } else {
            keep_alive
        };
        self.hub
            .spawn_legacy(async move { probes.probe(&name, plan, request, keep_alive).await })
            .await
            .context("Exit probe owner failed")?
    }

    pub(crate) async fn save(
        &self,
        name: String,
        original: String,
        text: String,
    ) -> Result<SaveOutcome> {
        let (reply, mut receiver) = oneshot::channel();
        let (progress, mut updates) = watch::channel(None);
        self.sender
            .send(Work {
                command: SupervisorCommand::Save {
                    name,
                    original,
                    text,
                },
                allow_runtime_uac: true,
                reply,
                progress,
            })
            .await
            .context("Native actor stopped")?;
        let result = loop {
            tokio::select! {
                result = &mut receiver => break result.map_err(|error| crate::error::classified(astra_management::v2::ErrorCode::OutcomeUnknown, anyhow::Error::new(error).context("Save outcome unknown; native actor stopped")))?,
                changed = updates.changed() => {
                    if changed.is_err() {
                        break receiver.await.map_err(|error| crate::error::classified(astra_management::v2::ErrorCode::OutcomeUnknown, anyhow::Error::new(error).context("Save outcome unknown; native actor stopped")))?;
                    }
                    let update = updates.borrow_and_update().clone();
                    if let Some(update) = update {
                        progress::report(update.phase, update.detail);
                    }
                }
            }
        }?;
        match result {
            SupervisorResult::Save(outcome) => Ok(outcome),
            _ => Err(anyhow::anyhow!("Unexpected supervisor save response")),
        }
    }

    pub(crate) async fn list(&self) -> Result<Vec<SupervisedRow>> {
        // Runtime observations can use the pushed snapshot, but startup
        // opt-in must reflect the saved file at this explicit refresh.
        // Keep filesystem reads independent of the mutation actor and
        // off the async worker, including while a long action is running.
        let rows = self.hub.list.borrow().clone();
        tokio::task::spawn_blocking(move || refresh_startup_details(rows))
            .await
            .unwrap_or_else(|error| Err(error.into()))
    }

    pub(crate) async fn monitor(&self, name: &str) -> Result<MonitorSnapshot> {
        let route = self.hub.route(name)?;
        let snapshot =
            crate::monitor::core(name, route.instance.kind, route.pid, &route.socket).await?;
        anyhow::ensure!(
            self.hub.route(name)?.pid == route.pid,
            "Core PID changed during monitor sample"
        );
        Ok(snapshot)
    }

    pub(crate) async fn runtime_sample(&self, name: &str) -> Result<serde_json::Value> {
        let route = self.hub.route(name)?;
        anyhow::ensure!(
            route.instance.kind == CoreKind::Proxy && route.pid.is_some(),
            "Select a running proxy"
        );
        let endpoint = astra_management::host_control::endpoint(&route.socket);
        let telemetry = timeout(
            Duration::from_secs(2),
            astra_management::host_control::request(
                &endpoint,
                astra_management::host_control::Command::Telemetry,
            ),
        )
        .await;
        let value = match telemetry {
            Ok(Ok(value)) => value,
            _ => {
                let enhanced = self
                    .hub
                    .updates
                    .borrow()
                    .instances
                    .get(name)
                    .and_then(|instance| instance.status.as_ref())
                    .and_then(|status| status.get("capabilities"))
                    .and_then(|value| value.as_array())
                    .is_some_and(|caps| {
                        caps.iter()
                            .any(|v| v.as_str() == Some("runtime_telemetry_v1"))
                    });
                anyhow::ensure!(!enhanced, "Host telemetry is temporarily unavailable; refresh before changing runtime state");
                match control::runtime_telemetry(&route.socket).await? {
                    Some(value) => value,
                    None => serde_json::to_value(
                        control::runtime(&route.socket, astra_model::runtime::Command::Snapshot)
                            .await?,
                    )?,
                }
            }
        };
        anyhow::ensure!(
            value.get("pid").and_then(|v| v.as_u64()) == route.pid.map(u64::from)
                && self.hub.route(name)?.pid == route.pid,
            "Core PID changed"
        );
        Ok(value)
    }

    pub(crate) async fn runtime_command(
        &self,
        name: String,
        command: astra_model::runtime::Command,
        expected_pid: Option<u32>,
    ) -> Result<astra_model::runtime::Snapshot> {
        match self
            .execute_with_runtime_policy(
                SupervisorCommand::Runtime {
                    name,
                    command,
                    expected_pid,
                },
                true,
            )
            .await?
        {
            SupervisorResult::Runtime(snapshot) => Ok(snapshot),
            _ => Err(anyhow::anyhow!("Unexpected supervisor runtime response")),
        }
    }

    pub(crate) async fn enable_tun_without_uac(
        &self,
        name: String,
        expected_pid: Option<u32>,
    ) -> Result<astra_model::runtime::Snapshot> {
        match self
            .execute_with_runtime_policy(
                SupervisorCommand::Runtime {
                    name,
                    command: astra_model::runtime::Command::Tun(true),
                    expected_pid,
                },
                false,
            )
            .await?
        {
            SupervisorResult::Runtime(snapshot) => Ok(snapshot),
            _ => Err(anyhow::anyhow!("Unexpected supervisor runtime response")),
        }
    }

    pub(crate) async fn node_tags(&self, name: &str) -> Result<Vec<String>> {
        let reader = self.hub.reader();
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || {
            let tags = reader.node_tags(&name)?;
            let json_len = serde_json::to_string(&tags)?.len();
            anyhow::ensure!(
                json_len < 900 * 1024,
                "Node suggestions exceed response limit"
            );
            Ok(tags)
        })
        .await
        .unwrap_or_else(|e| Err(e.into()))
    }

    pub(crate) async fn subscription_nodes(
        &self,
        name: &str,
    ) -> Result<std::collections::BTreeMap<String, astra_management::v2::SubscriptionNodes>> {
        let reader = self.hub.reader();
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || {
            let instance = reader.instance(&name)?;
            anyhow::ensure!(instance.kind == CoreKind::Proxy, "Select a proxy instance");
            crate::subscription_view::read_in(&reader.runtime_dir, &instance.config)
        })
        .await
        .unwrap_or_else(|e| Err(e.into()))
    }

    pub(crate) async fn log_level(&self, name: &str) -> Result<LogLevel> {
        if crate::tui_log::source_name(name).is_some() {
            Ok(LogLevel::Info)
        } else {
            self.hub.route(name).map(|_| {
                self.hub
                    .base
                    .borrow()
                    .levels
                    .get(name)
                    .copied()
                    .unwrap_or_default()
            })
        }
    }

    pub(crate) async fn logs(&self, name: &str) -> Result<String> {
        let reader = self.hub.reader();
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || reader.read_logs(&name))
            .await
            .unwrap_or_else(|e| Err(e.into()))
    }

    pub(crate) fn update_status(&self) -> UpdateStatus {
        self.hub.updates.borrow().clone()
    }

    pub(crate) async fn update_operation_status(
        &self,
        operation_id: &str,
    ) -> Result<UpdateStatus> {
        let home = self.hub.home.clone();
        let status = self.hub.updates.borrow().clone();
        let id = operation_id.to_owned();
        tokio::task::spawn_blocking(move || Manager::lookup_update_operation(&home, status, &id))
            .await
            .unwrap_or_else(|error| Err(error.into()))
    }

    pub(crate) async fn wait_elevation(
        &self,
        name: &str,
        ticket: &str,
    ) -> Result<astra_model::runtime::Snapshot> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let mut updates = self.hub.wait_elevation(name, ticket)?;
            let outcome = timeout(Duration::from_secs(150), async {
                loop {
                    if let Some(outcome) = updates.borrow().clone() {
                        return outcome;
                    }
                    if updates.changed().await.is_err() {
                        return super::elevation::Outcome::Failed(
                            "Elevation request was replaced".into(),
                        );
                    }
                }
            })
            .await
            .map_err(|_| anyhow::anyhow!("Timed out waiting for the elevated core"))?;
            outcome.into_result()
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (name, ticket);
            Err(anyhow::anyhow!("TUN elevation is supported on Linux only"))
        }
    }

    pub(crate) async fn diagnostic_targets(&self, name: &str) -> Result<Vec<String>> {
        let _permit = self
            .diagnostics
            .try_acquire()
            .context("Diagnostics are busy; retry shortly")?;
        let plan = self.hub.plan(name)?;
        self.hub
            .spawn_legacy(async move { plan.run_targets().await })
            .await
            .context("Legacy diagnostic owner failed")?
    }

    pub(crate) async fn diagnostics_all(
        &self,
        name: &str,
    ) -> Result<astra_model::diagnostics::Report> {
        let _permit = self
            .diagnostics
            .try_acquire()
            .context("Diagnostics are busy; retry shortly")?;
        let plan = self.hub.plan(name)?;
        self.hub
            .spawn_legacy(async move { plan.run_diagnostics(None).await })
            .await
            .context("Legacy diagnostic owner failed")?
    }

    pub(crate) async fn execute(&self, command: SupervisorCommand) -> Result<SupervisorResult> {
        self.execute_with_runtime_policy(command, true).await
    }

    pub(crate) async fn shutdown(&self) -> Result<String> {
        match self.execute(SupervisorCommand::Shutdown).await? {
            SupervisorResult::Done(message) => Ok(message),
            _ => Err(anyhow::anyhow!("Unexpected shutdown response")),
        }
    }

    async fn execute_with_runtime_policy(
        &self,
        command: SupervisorCommand,
        allow_runtime_uac: bool,
    ) -> Result<SupervisorResult> {
        if allow_runtime_uac {
            if let SupervisorCommand::Runtime {
                name,
                command,
                expected_pid,
            } = &command
            {
                if let astra_model::runtime::Command::TestGroup(group) = command {
                    return Ok(SupervisorResult::Runtime(
                        self.hub
                            .manual_group_test(name.clone(), group.clone(), *expected_pid)
                            .await?,
                    ));
                }
                #[cfg(windows)]
                let defer_to_actor = matches!(command, astra_model::runtime::Command::Tun(true));
                #[cfg(not(windows))]
                let defer_to_actor = false;
                if !defer_to_actor {
                    let route = self.hub.route(name)?;
                    anyhow::ensure!(
                        route.instance.kind == CoreKind::Proxy && route.pid.is_some(),
                        "Select a running proxy"
                    );
                    anyhow::ensure!(
                        expected_pid.is_none() || *expected_pid == route.pid,
                        "Core PID changed; refresh before changing runtime state"
                    );
                    let snapshot = control::runtime(&route.socket, command.clone()).await?;
                    anyhow::ensure!(
                        Some(snapshot.pid) == route.pid && self.hub.route(name)?.pid == route.pid,
                        "Core PID changed"
                    );
                    return Ok(SupervisorResult::Runtime(snapshot));
                }
            }
        }
        let shutdown = matches!(command, SupervisorCommand::Shutdown);
        let result = if matches!(
            &command,
            SupervisorCommand::UpdateSubscriptions(name)
                if self.hub.route(name).is_ok_and(|r| r.pid.is_none())
        ) {
            let SupervisorCommand::UpdateSubscriptions(name) = &command else {
                unreachable!();
            };
            let _permit = self
                .diagnostics
                .try_acquire()
                .context("Diagnostics are busy; retry shortly")?;
            let plan = self.hub.plan(name)?;
            let message = self
                .hub
                .spawn_legacy(async move { plan.run_refresh().await })
                .await
                .context("Legacy diagnostic owner failed")??;
            Ok(SupervisorResult::Done(message))
        } else {
            let (reply, mut response) = oneshot::channel();
            let (progress, mut updates) = watch::channel(None);
            self.sender
                .send(Work {
                    command,
                    allow_runtime_uac,
                    reply,
                    progress,
                })
                .await
                .context("Native actor stopped")?;
            loop {
                tokio::select! {
                    result = &mut response => break result.map_err(|error| crate::error::classified(astra_management::v2::ErrorCode::OutcomeUnknown, anyhow::Error::new(error).context("Native actor outcome unknown")))?,
                    changed = updates.changed() => {
                        if changed.is_err() {
                            break response.await.map_err(|error| crate::error::classified(astra_management::v2::ErrorCode::OutcomeUnknown, anyhow::Error::new(error).context("Native actor outcome unknown")))?;
                        }
                        let update = updates.borrow_and_update().clone();
                        if let Some(update) = update {
                            progress::report(update.phase, update.detail);
                        }
                    }
                }
            }
        };
        if shutdown {
            let _ = self.stopped.send(()).await;
        }
        result
    }

    pub(crate) async fn nettool(
        &self,
        name: &str,
        request: astra_model::nettool::Request,
        output: mpsc::Sender<astra_model::nettool::Event>,
    ) -> Result<Vec<astra_model::nettool::Event>> {
        let _permit = self
            .diagnostics
            .try_acquire()
            .context("Diagnostics are busy; retry shortly")?;
        let plan = self.hub.plan(name)?;
        let (tx, mut rx) = mpsc::channel(64);
        let producer = self
            .hub
            .spawn_legacy(async move { plan.nettool(request, tx).await });
        let _guard = AbortTasks(vec![producer.abort_handle()]);
        let mut events = Vec::new();
        let received = async {
            while let Some(event) = rx.recv().await {
                let done = matches!(event, astra_model::nettool::Event::Done);
                anyhow::ensure!(events.len() < 256, "Network event limit exceeded");
                let _ = output.send(event.clone()).await;
                events.push(event);
                if done {
                    break;
                }
            }
            Ok::<_, anyhow::Error>(events)
        }
        .await;
        drop(rx);
        let produced = producer.await.context("Legacy network tool owner failed")?;
        produced?;
        received
    }

    pub(crate) async fn diagnostics(
        &self,
        name: &str,
        targets: Vec<String>,
        output: mpsc::Sender<astra_model::diagnostics::Event>,
    ) -> Result<astra_model::diagnostics::Report> {
        use astra_model::diagnostics::{Event, Report};
        let _permit = self
            .diagnostics
            .try_acquire()
            .context("Diagnostics are busy; retry shortly")?;
        let plan = self.hub.plan(name)?;
        let (tx, mut rx) = mpsc::channel(64);
        let producer = self
            .hub
            .spawn_legacy(async move { plan.stream(targets, tx).await });
        let _guard = AbortTasks(vec![producer.abort_handle()]);
        let mut report = Report {
            url: String::new(),
            running_config: false,
            probes: vec![],
        };
        let mut count = 0;
        let received = async {
            while let Some(event) = rx.recv().await {
                count += 1;
                anyhow::ensure!(count <= 4096, "Diagnostics event limit exceeded");
                match &event {
                    Event::Started {
                        url,
                        running_config,
                        ..
                    } => {
                        report.url = url.clone();
                        report.running_config = *running_config;
                    }
                    Event::Finished { probe } => report.probes.push(probe.clone()),
                    _ => {}
                }
                let done = matches!(event, Event::Done);
                let _ = output.send(event).await;
                if done {
                    break;
                }
            }
            Ok::<_, anyhow::Error>(report)
        }
        .await;
        drop(rx);
        let produced = producer.await.context("Legacy diagnostic owner failed")?;
        produced?;
        received
    }
}

pub(super) async fn run(
    mut manager: Manager,
    ready: Option<oneshot::Sender<InstanceSupervisor>>,
) -> Result<()> {
    let hub = Hub::new(&manager)?;
    manager.publisher = Some(hub.clone());
    let (sender, mut requests) = mpsc::channel::<Work>(32);
    let (stopped, mut stop) = mpsc::channel::<()>(1);
    let (elevation_sender, mut elevation_events) = mpsc::unbounded_channel::<ElevationEvent>();
    manager.elevation_events = Some(elevation_sender);
    let actor_hub = hub.clone();
    let mut owned_tasks = AbortTasks(Vec::new());
    let mut actor = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            tokio::select! {
                Some(event) = elevation_events.recv() => {
                    apply_elevation(&mut manager, event).await;
                    actor_hub.publish(&manager);
                }
                work = requests.recv() => {
                    let Some(work) = work else {
                        return Err(anyhow::anyhow!("manager command channel closed unexpectedly"));
                    };
                    let title = work.command.description();
                    let shutdown = matches!(work.command, SupervisorCommand::Shutdown);
                    actor_hub.log.write("manager", &format!("started {title}"));
                    work.progress.send_replace(Some(progress::Progress::new("Running", title.clone())));
                    let result = progress::scope(work.progress, async {
                        if !work.allow_runtime_uac {
                            let SupervisorCommand::Runtime { name, command, expected_pid } = work.command else {
                                anyhow::bail!("Non-interactive runtime policy requires a runtime command");
                            };
                            manager.reap()?;
                            Ok(SupervisorResult::Runtime(
                                manager.execute_runtime_with_policy(name, command, expected_pid, false).await?
                            ))
                        } else {
                            manager.execute(work.command).await
                        }
                    }).await;
                    let shutdown_error = if shutdown {
                        result.as_ref().err().map(|error| format!("{error:#}"))
                    } else {
                        None
                    };
                    let failed = result.is_err();
                    actor_hub.log.write("manager", &format!("{} {title}", if failed { "failed" } else { "completed" }));
                    actor_hub.publish(&manager);
                    let _ = work.reply.send(result);
                    if shutdown {
                        if let Some(error) = shutdown_error {
                            return Err(anyhow::anyhow!(error));
                        }
                        break;
                    }
                }
                _ = tick.tick() => {
                    let _ = manager.reap();
                    if manager.updates.status.operation.as_ref().is_none_or(|operation| operation.phase.terminal()) {
                        manager.updates.status.rule_sync_error = match manager.refresh_rule_generations().await {
                            Ok(()) => None,
                            Err(error) => {
                                let message = format!("rule generation refresh deferred: {error:#}");
                                actor_hub.log.write("manager", &message);
                                Some(message)
                            }
                        };
                    }
                    actor_hub.publish(&manager);
                }
            }
        }
        Ok::<(), anyhow::Error>(())
    });
    owned_tasks.0.push(actor.abort_handle());
    let poll_hub = hub.clone();
    let mut polling = tokio::spawn(async move {
        let mut tick = tokio::time::interval(crate::UI_REFRESH_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let base = poll_hub.base.borrow().clone();
            let rows = base.rows;
            let routes = &base.routes;
            let rows: Vec<SupervisedRow> = stream::iter(rows)
                .map(|mut row| async move {
                    if let Some(pid) = row.pid {
                        match control::request(&routes[&row.instance.name].socket, Command::Status)
                            .await
                        {
                            Ok(status) if status.pid == pid => {
                                row.uptime = status.uptime_secs;
                                row.state = "Running".into();
                            }
                            _ => row.state = "Unresponsive".into(),
                        }
                    }
                    row
                })
                .buffered(8)
                .collect()
                .await;
            if poll_hub.base.borrow().generation == base.generation {
                poll_hub.list.send_replace(rows);
            }
        }
    });
    owned_tasks.0.push(polling.abort_handle());
    let update_hub = hub.clone();
    let mut update_polling = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let routes: Vec<_> = update_hub
                .base
                .borrow()
                .routes
                .iter()
                .filter(|(_, route)| route.instance.kind == CoreKind::Proxy && route.pid.is_some())
                .map(|(name, route)| (name.clone(), route.clone()))
                .collect();
            let observed: Vec<_> = stream::iter(routes)
                .map(|(name, route)| async move {
                    let endpoint = astra_management::host_control::endpoint(&route.socket);
                    let result = timeout(
                        Duration::from_millis(750),
                        astra_management::host_control::request(
                            &endpoint,
                            astra_management::host_control::Command::Status,
                        ),
                    )
                    .await;
                    let instance = match result {
                        Ok(Ok(value)) => UpdateInstance {
                            pid: route.pid,
                            reachable: true,
                            status: Some(value),
                            error: None,
                        },
                        Ok(Err(error)) => UpdateInstance {
                            pid: route.pid,
                            error: Some(format!("Legacy host or unavailable: {error:#}")),
                            ..Default::default()
                        },
                        Err(_) => UpdateInstance {
                            pid: route.pid,
                            error: Some("Host status timed out".into()),
                            ..Default::default()
                        },
                    };
                    (name, route.pid, instance)
                })
                .buffer_unordered(4)
                .collect()
                .await;
            let instances = observed
                .into_iter()
                .filter(|(name, pid, _)| {
                    update_hub.route(name).is_ok_and(|route| route.pid == *pid)
                })
                .map(|(name, _, instance)| (name, instance))
                .collect();
            update_hub.updates.send_modify(|status| {
                status.instances = instances;
                status.observed_at_ms = progress::now_ms();
                apply_instance_gate(status);
            });
        }
    });
    let diagnostics = Arc::new(Semaphore::new(2));
    owned_tasks.0.push(update_polling.abort_handle());
    if let Some(ready) = ready {
        let _ = ready.send(InstanceSupervisor {
            hub: hub.clone(),
            sender: sender.clone(),
            stopped: stopped.clone(),
            diagnostics: diagnostics.clone(),
            probes: Default::default(),
        });
    }
    let signal = astra_ipc::shutdown_signal();
    tokio::pin!(signal);
    let mut actor_joined = false;
    let outcome = loop {
        tokio::select! {
            result = &mut actor => {
                actor_joined = true;
                let result = result.context("native manager actor failed").and_then(|result| result);
                if result.is_ok() {
                    // Shutdown's caller must flush its acknowledgement before
                    // the supervisor finishes.
                    let _ = timeout(Duration::from_secs(3), stop.recv()).await;
                }
                break result;
            }
            result = &mut polling => break Err(anyhow::anyhow!("manager status observer stopped unexpectedly: {result:?}")),
            result = &mut update_polling => break Err(anyhow::anyhow!("manager update observer stopped unexpectedly: {result:?}")),
            result = &mut signal => break result.map_err(Into::into),
            _ = stop.recv() => break Ok(()),
        }
    };
    polling.abort();
    update_polling.abort();
    if outcome.is_err() {
        // Aborting management detaches committed services; candidates retain RAII cleanup.
        actor.abort();
    } else if !actor.is_finished() {
        let (reply, _) = oneshot::channel();
        let (progress, _) = watch::channel(None);
        let _ = timeout(
            Duration::from_secs(3),
            sender.send(Work {
                command: SupervisorCommand::Shutdown,
                allow_runtime_uac: true,
                reply,
                progress,
            }),
        )
        .await;
    }
    drop(sender);
    if !actor_joined {
        match timeout(Duration::from_secs(35), &mut actor).await {
            Ok(Err(error)) if outcome.is_ok() => {
                return Err(error).context("manager shutdown actor failed")
            }
            Ok(Ok(Err(error))) if outcome.is_ok() => {
                return Err(error).context("manager shutdown incomplete")
            }
            Err(_) => {
                actor.abort();
                return Err(anyhow::anyhow!(
                    "manager shutdown timed out; inspect retained core identities"
                ));
            }
            _ => {}
        }
    }
    outcome
}

fn refresh_startup_details(mut rows: Vec<SupervisedRow>) -> Result<Vec<SupervisedRow>> {
    for row in &mut rows {
        let auto_start = read_config_auto_start(&row.instance.config);
        row.details.config_unavailable = auto_start.is_err();
        row.details.auto_start = auto_start.unwrap_or(false);
    }
    Ok(rows)
}

#[cfg(test)]
#[path = "../test/manager_server_update_status_test.rs"]
mod update_status_tests;

#[cfg(test)]
#[path = "../test/manager_server_runtime_policy_test.rs"]
mod runtime_policy_tests;

#[cfg(all(test, unix))]
#[path = "../test/manager_server_network_gate_test.rs"]
mod network_gate_tests;
