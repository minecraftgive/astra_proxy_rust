//! A serialized mutation actor with fast non-blocking reads and on-demand status checks.
use super::*;
mod group_diagnostic;
use astra_ipc::progress;
use futures_util::{stream, StreamExt};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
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
    rows: Vec<SupervisedRow>,
    routes: HashMap<String, Route>,
    registry: Registry,
    levels: HashMap<String, LogLevel>,
}
struct CachedInstancePublish {
    config_path: PathBuf,
    running_gen: Option<u64>,
    config_stamp: Option<FileStamp>,
    routing_stamp: Option<FileStamp>,
    recovery_stamp: Option<FileStamp>,
    settings_stamp: Option<FileStamp>,
    node_stamps: Vec<(PathBuf, Option<FileStamp>)>,
    changed: bool,
    details: InstanceDetails,
}

pub(super) struct Hub {
    runtime_dir: PathBuf,
    network_scheduler: std::sync::OnceLock<Arc<crate::network::Scheduler>>,
    home: PathBuf,
    config: PathBuf,
    bin: PathBuf,
    state: crate::registry::Registry,
    base: watch::Sender<Base>,
    log: Arc<crate::tui_log::Log>,
    last_states: std::sync::Mutex<HashMap<String, String>>,
    details_cache: std::sync::Mutex<HashMap<String, CachedInstancePublish>>,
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
            state: manager.state.clone(),
            base: watch::channel(initial).0,
            log: Arc::new(crate::tui_log::Log::session(&manager.home, "tui")?),
            last_states: std::sync::Mutex::new(HashMap::new()),
            details_cache: std::sync::Mutex::new(HashMap::new()),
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
        let mut rows = Vec::with_capacity(manager.registry.instances.len());
        let mut routes = HashMap::new();
        let mut transitions = Vec::new();
        let mut cache = self.details_cache.lock().unwrap();
        for instance in &manager.registry.instances {
            let run = manager.running.get(&instance.name);
            let pid = run.and_then(|r| r.child.id());
            let state = if pid.is_some() {
                "Running".to_owned()
            } else {
                manager
                    .exits
                    .get(&instance.name)
                    .cloned()
                    .unwrap_or_else(|| "Stopped".into())
            };
            let socket = manager.socket(&instance.name);
            let running_gen = run.map(|r| r.generation);
            let config_stamp = file_stamp(&instance.config);
            let routing_stamp =
                file_stamp(&astra_model::config::routing::routing_path_for(&instance.config));
            let recovery_stamp = file_stamp(&socket.with_extension("recovery.json"));
            let settings_stamp =
                astra_platform::instance_settings::path_in(&manager.runtime_dir, &instance.config)
                    .ok()
                    .and_then(|path| file_stamp(&path));
            let (changed, mut details) = match cache.get(&instance.name) {
                Some(entry)
                    if entry.config_path == instance.config
                        && entry.running_gen == running_gen
                        && entry.config_stamp == config_stamp
                        && entry.routing_stamp == routing_stamp
                        && entry.recovery_stamp == recovery_stamp
                        && entry.settings_stamp == settings_stamp
                        && entry
                            .node_stamps
                            .iter()
                            .all(|(path, stamp)| file_stamp(path) == *stamp) =>
                {
                    let mut details = entry.details.clone();
                    manager.refresh_dynamic_details(instance, &mut details);
                    (entry.changed, details)
                }
                _ => {
                    let changed =
                        run.is_some_and(|r| crate::manager::instance_changed(instance, r, None));
                    let (details, node_paths) = manager.details_with_node_paths(instance);
                    let node_stamps = node_paths
                        .into_iter()
                        .map(|path| {
                            let stamp = file_stamp(&path);
                            (path, stamp)
                        })
                        .collect();
                    cache.insert(
                        instance.name.clone(),
                        CachedInstancePublish {
                            config_path: instance.config.clone(),
                            running_gen,
                            config_stamp,
                            routing_stamp,
                            recovery_stamp,
                            settings_stamp,
                            node_stamps,
                            changed,
                            details: details.clone(),
                        },
                    );
                    (changed, details)
                }
            };
            #[cfg(target_os = "macos")]
            if details.elevation_supported && astra_platform::macos_helper::is_available() {
                // When the persistent privileged helper is reachable, unprivileged
                // astra-core can hot-enable TUN directly via control::runtime without
                // osascript elevation or process restart.
                details.elevation_supported = false;
            }
            routes.insert(
                instance.name.clone(),
                Route {
                    instance: instance.clone(),
                    pid,
                    socket,
                },
            );
            transitions.push((instance.name.clone(), state.clone()));
            rows.push(SupervisedRow {
                instance: instance.clone(),
                pid,
                state,
                uptime: 0,
                changed,
                details,
            });
        }
        cache.retain(|name, _| routes.contains_key(name));
        drop(cache);
        self.base.send_replace(Base {
            rows,
            routes,
            registry: manager.registry.clone(),
            levels: manager.runtime.log_levels.clone(),
        });
        let changed: Vec<(String, String)> = {
            let mut last = self.last_states.lock().unwrap();
            let current_names: HashSet<&str> =
                transitions.iter().map(|(n, _)| n.as_str()).collect();
            let mut changed = Vec::new();
            last.retain(|name, _| {
                if current_names.contains(name.as_str()) {
                    true
                } else {
                    changed.push((name.clone(), "removed".to_owned()));
                    false
                }
            });
            for (name, state) in transitions {
                if last.get(&name).map(String::as_str) != Some(state.as_str()) {
                    last.insert(name.clone(), state.clone());
                    changed.push((name, state));
                }
            }
            changed
        };
        for (name, state) in changed {
            let _ = self.state.emit_event(
                None,
                "profile_state",
                &format!("{name}: {state}"),
                Some(astra_ipc::management::v2::EventPayload::ProfileState {
                    instance: name,
                    state,
                }),
            );
        }
    }
    fn reader(&self) -> Manager {
        let base = self.base.borrow();
        Manager {
            runtime_dir: self.runtime_dir.clone(),
            home: self.home.clone(),
            config_home: self.config.clone(),
            bin: self.bin.clone(),
            state: self.state.clone(),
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
                astra_ipc::management::v2::ErrorCode::NotFound,
                "Unknown instance",
            )
        })
    }
    fn plan(&self, name: &str) -> Result<DiagnosticPlan> {
        let route = self.route(name)?;
        Ok(DiagnosticPlan {
            runtime_dir: self.runtime_dir.clone(),
            log_path: astra_platform::log_sessions::latest_or_new(&self.home, name)?,
            executable: self.bin.join(astra_platform::platform::executable(CORE_BINARY)),
            diagnostic_executable: crate::manager::default_diagnostic_executable(&self.bin)?,
            config_path: route.instance.config.clone(),
            text: if route.pid.is_some() {
                String::new()
            } else {
                read_config(&route.instance.config)?
            },
            routing_text: None,
            node_files: None,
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

    #[allow(dead_code)]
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
                result = &mut receiver => break result.map_err(|error| crate::error::classified(astra_ipc::management::v2::ErrorCode::OutcomeUnknown, anyhow::Error::new(error).context("Save outcome unknown; native actor stopped")))?,
                changed = updates.changed() => {
                    if changed.is_err() {
                        break receiver.await.map_err(|error| crate::error::classified(astra_ipc::management::v2::ErrorCode::OutcomeUnknown, anyhow::Error::new(error).context("Save outcome unknown; native actor stopped")))?;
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

    async fn probe_rows(
        base: &Base,
        statuses: &mut HashMap<(String, u32), u64>,
        failed: &mut HashSet<(String, u32)>,
    ) -> bool {
        let targets: Vec<(String, u32, PathBuf)> = base
            .rows
            .iter()
            .filter_map(|row| {
                let pid = row.pid?;
                let key = (row.instance.name.clone(), pid);
                if statuses.contains_key(&key) || failed.contains(&key) {
                    return None;
                }
                base.routes
                    .get(&row.instance.name)
                    .map(|route| (row.instance.name.clone(), pid, route.socket.clone()))
            })
            .collect();
        if targets.is_empty() {
            return false;
        }
        let results: Vec<(String, u32, Option<u64>)> = stream::iter(targets)
            .map(|(name, pid, socket)| async move {
                let uptime = match control::request(&socket, Command::Status).await {
                    Ok(status) if status.pid == pid => Some(status.uptime_secs),
                    _ => None,
                };
                (name, pid, uptime)
            })
            .buffered(8)
            .collect()
            .await;
        let mut any_failed = false;
        for (name, pid, uptime) in results {
            match uptime {
                Some(uptime) => {
                    statuses.insert((name, pid), uptime);
                }
                None => {
                    failed.insert((name, pid));
                    any_failed = true;
                }
            }
        }
        any_failed
    }

    pub(crate) async fn list(&self) -> Result<Vec<SupervisedRow>> {
        // Probe running core status on demand and trigger a prompt reap if any
        // core exited or stopped answering; keep disk reads off the actor.
        let mut base = self.hub.base.borrow().clone();
        let mut statuses = HashMap::new();
        let mut failed = HashSet::new();
        if Self::probe_rows(&base, &mut statuses, &mut failed).await {
            let (reply, receiver) = oneshot::channel();
            let (progress, _) = watch::channel(None);
            if self
                .sender
                .try_send(Work {
                    command: SupervisorCommand::Reap,
                    allow_runtime_uac: true,
                    reply,
                    progress,
                })
                .is_ok()
            {
                let _ = timeout(Duration::from_millis(100), receiver).await;
            }
            base = self.hub.base.borrow().clone();
            Self::probe_rows(&base, &mut statuses, &mut failed).await;
        }
        let mut rows = base.rows;
        for row in &mut rows {
            if let Some(pid) = row.pid {
                let key = (row.instance.name.clone(), pid);
                if let Some(&uptime) = statuses.get(&key) {
                    row.uptime = uptime;
                    row.state = "Running".into();
                } else if failed.contains(&key) {
                    row.state = "Unresponsive".into();
                }
            }
        }
        let root = self.hub.runtime_dir.clone();
        tokio::task::spawn_blocking(move || refresh_startup_details(&root, rows))
            .await
            .unwrap_or_else(|error| Err(error.into()))
    }

    #[cfg(test)]
    pub(crate) async fn runtime_sample(&self, name: &str) -> Result<serde_json::Value> {
        let route = self.hub.route(name)?;
        anyhow::ensure!(route.pid.is_some(), "Select a running core");
        let value = control::runtime_telemetry(&route.socket).await?;
        anyhow::ensure!(
            value.get("pid").and_then(|v| v.as_u64()) == route.pid.map(u64::from)
                && self.hub.route(name)?.pid == route.pid,
            "Core PID changed"
        );
        Ok(value)
    }

    pub(crate) async fn node_tags(&self, name: &str) -> Result<Vec<String>> {
        let live_snapshot = match self.hub.route(name) {
            Ok(route) if route.pid.is_some() => {
                match timeout(Duration::from_secs(2), control::config_snapshot(&route.socket)).await {
                    Ok(Ok(snapshot)) if Some(snapshot.pid) == route.pid => Some(snapshot),
                    _ => None,
                }
            }
            _ => None,
        };
        let reader = self.hub.reader();
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || {
            let tags = reader.node_tags_with_snapshot(&name, live_snapshot.as_ref())?;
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

    pub(crate) async fn node_sources(
        &self,
        name: &str,
    ) -> Result<Vec<astra_ipc::management::v2::NodeSourceInfo>> {
        let reader = self.hub.reader();
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || reader.node_sources(&name))
            .await
            .unwrap_or_else(|e| Err(e.into()))
    }

    pub(crate) async fn nodes_document(
        &self,
        name: &str,
        path: Option<PathBuf>,
    ) -> Result<astra_ipc::management::v2::NodesDocument> {
        let reader = self.hub.reader();
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || reader.nodes_document(&name, path))
            .await
            .unwrap_or_else(|e| Err(e.into()))
    }

    pub(crate) async fn subscription_nodes(
        &self,
        name: &str,
    ) -> Result<std::collections::BTreeMap<String, astra_ipc::management::v2::SubscriptionNodes>>
    {
        let reader = self.hub.reader();
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || {
            let instance = reader.instance(&name)?;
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

    #[cfg(test)]
    pub(crate) async fn logs(&self, name: &str) -> Result<String> {
        let reader = self.hub.reader();
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || reader.read_logs(&name))
            .await
            .unwrap_or_else(|e| Err(e.into()))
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
                let defer_to_actor = matches!(
                    command,
                    astra_model::runtime::Command::Tun(true)
                        | astra_model::runtime::Command::SetModes {
                            tun: Some(true),
                            ..
                        }
                );
                #[cfg(not(windows))]
                let defer_to_actor = false;
                if !defer_to_actor {
                    let route = self.hub.route(name)?;
                    anyhow::ensure!(route.pid.is_some(), "Select a running core");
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
            let reader = self.hub.reader();
            let sub_name = name.clone();
            tokio::task::spawn_blocking(move || -> Result<()> {
                let instance = reader.instance(&sub_name)?;
                crate::manager::nodes::migrate_legacy_subscriptions_if_needed(
                    &instance.config,
                    &reader.home,
                    &reader.config_home,
                    &reader.runtime_dir,
                    Some(&sub_name),
                )?;
                Ok(())
            })
            .await
            .map_err(anyhow::Error::from)
            .and_then(|res| res)?;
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
                    result = &mut response => break result.map_err(|error| crate::error::classified(astra_ipc::management::v2::ErrorCode::OutcomeUnknown, anyhow::Error::new(error).context("Native actor outcome unknown")))?,
                    changed = updates.changed() => {
                        if changed.is_err() {
                            break response.await.map_err(|error| crate::error::classified(astra_ipc::management::v2::ErrorCode::OutcomeUnknown, anyhow::Error::new(error).context("Native actor outcome unknown")))?;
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
                    let reaped = manager.reap().unwrap_or(false);
                    if reaped || !manager.running.is_empty() {
                        actor_hub.publish(&manager);
                    }
                }
            }
        }
        Ok::<(), anyhow::Error>(())
    });
    owned_tasks.0.push(actor.abort_handle());
    let diagnostics = Arc::new(Semaphore::new(2));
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
    let outcome = tokio::select! {
        result = &mut actor => {
            actor_joined = true;
            let result = result.context("native manager actor failed").and_then(|result| result);
            if result.is_ok() {
                // Shutdown's caller must flush its acknowledgement before
                // the supervisor finishes.
                let _ = timeout(Duration::from_secs(3), stop.recv()).await;
            }
            result
        }
        result = &mut signal => result.map_err(Into::into),
        _ = stop.recv() => Ok(()),
    };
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

fn refresh_startup_details(
    runtime_dir: &Path,
    mut rows: Vec<SupervisedRow>,
) -> Result<Vec<SupervisedRow>> {
    for row in &mut rows {
        let auto_start = read_config_auto_start(runtime_dir, &row.instance.config);
        row.details.config_unavailable = auto_start.is_err();
        row.details.auto_start = auto_start.unwrap_or(false);
    }
    Ok(rows)
}

#[cfg(test)]
#[path = "../test/manager_server_runtime_policy_test.rs"]
mod runtime_policy_tests;

#[cfg(all(test, unix))]
#[path = "../test/manager_server_network_gate_test.rs"]
mod network_gate_tests;
