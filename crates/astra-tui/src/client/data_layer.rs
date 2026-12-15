//! Unified declarative client data layer.
//!
//! Frontends (TUI and headless `astra-client` consumers) declare what data and
//! cadence they need via [`DataDemand`], without caring whether the underlying
//! transport uses cursor long-poll (`Query::Events`), strongly-typed bincode
//! delta streams (`Command::WatchTelemetryStream`), legacy `WatchTelemetry` /
//! single-shot fallback, or event replay (`resync_required` / `Reset` / `Resync`).

use crate::client::{
    activity::ActivitySubview,
    bootstrap,
    feeds::{Feed, PollUpdate},
    i18n::t,
    navigation, operations,
    protocol::*,
    state::Client,
};
use anyhow::Result;
use astra_ipc::control::stream::{self as control_stream, Reading};
use astra_model::{
    control::{topics, Identity, ProcessIdentity, Subscription, TelemetryBaseline, TYPED_STREAM_VERSION},
    monitor::InternalSnapshot,
    runtime::TelemetryFrame,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::{Duration, Instant},
};
use tokio::{
    sync::{watch, Notify},
    task::JoinHandle,
};

const INITIAL_RECONNECT_DELAY_MS: u64 = 50;
const MAX_RECONNECT_DELAY_MS: u64 = 2000;

/// Declarative data requirement for a frontend view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataDemand {
    pub instances: bool,
    pub telemetry_topics: u8,
    pub telemetry_interval_ms: u64,
    pub paused: bool,
}

impl Default for DataDemand {
    fn default() -> Self {
        Self::for_view(
            navigation::HOME,
            ActivitySubview::Connections,
            false,
            bootstrap::UI_REFRESH_INTERVAL.as_millis() as u64,
            false,
        )
    }
}

impl DataDemand {
    /// Compute the optimal data demand for the active frontend view.
    pub fn for_view(
        page: usize,
        activity_subview: ActivitySubview,
        monitor_open: bool,
        base_interval_ms: u64,
        paused: bool,
    ) -> Self {
        let (mut telemetry_topics, telemetry_interval_ms) = match page {
            navigation::OVERVIEW => (
                topics::OVERVIEW | topics::GROUPS | topics::CONNECTIONS | topics::PROCESS,
                base_interval_ms,
            ),
            navigation::PROXIES => (topics::GROUPS | topics::OVERVIEW, base_interval_ms),
            navigation::CONNECTIONS => (
                topics::CONNECTIONS | topics::OVERVIEW | topics::PROCESS,
                (base_interval_ms / 2).max(500),
            ),
            navigation::DNS => (
                topics::DNS | topics::OVERVIEW,
                (base_interval_ms / 2).max(500),
            ),
            navigation::MONITOR => (
                topics::OVERVIEW | topics::PROCESS | topics::MONITOR | topics::CONNECTIONS,
                base_interval_ms,
            ),
            navigation::LOGS => (topics::OVERVIEW, base_interval_ms.max(2000)),
            _ => (topics::OVERVIEW, base_interval_ms.max(2000)),
        };
        let _ = activity_subview;
        if monitor_open {
            telemetry_topics |= topics::MONITOR;
        }
        Self {
            instances: true,
            telemetry_topics,
            telemetry_interval_ms,
            paused,
        }
    }

    /// Low-frequency background demand when the UI is minimized or unfocused.
    pub fn background() -> Self {
        Self {
            instances: true,
            telemetry_topics: topics::OVERVIEW,
            telemetry_interval_ms: 5000,
            paused: false,
        }
    }
}

type RuntimeKey = (String, u32, Option<PathBuf>, Option<String>);

#[derive(Default)]
struct NudgeTargets {
    list: Weak<Notify>,
    runtime: Option<Weak<Notify>>,
}

impl NudgeTargets {
    fn notify_all(&self) {
        let list = self.list.upgrade();
        let runtime = self.runtime.as_ref().and_then(Weak::upgrade);
        if let Some(nudge) = list {
            nudge.notify_one();
        }
        if let Some(nudge) = runtime {
            nudge.notify_one();
        }
    }
}

type NudgeRegistry = Mutex<HashMap<usize, Vec<Weak<Mutex<NudgeTargets>>>>>;

fn nudge_registry() -> &'static NudgeRegistry {
    static REGISTRY: OnceLock<NudgeRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn nudge(notify: &Arc<Notify>) {
    let key = Arc::as_ptr(notify) as usize;
    let targets: Vec<Arc<Mutex<NudgeTargets>>> = {
        let mut map = nudge_registry().lock().unwrap();
        let Some(entries) = map.get_mut(&key) else {
            return;
        };
        entries.retain(|entry| entry.strong_count() > 0);
        let active: Vec<_> = entries.iter().filter_map(Weak::upgrade).collect();
        if entries.is_empty() {
            map.remove(&key);
        }
        active
    };
    for target in targets {
        target.lock().unwrap().notify_all();
    }
}

fn baseline_to_frame(baseline: &TelemetryBaseline) -> TelemetryFrame {
    TelemetryFrame {
        view: baseline.view.clone(),
        process: baseline.process,
        upload_bps: baseline.upload_bps,
        download_bps: baseline.download_bps,
        sampled_at_ms: baseline.sampled_at_ms,
    }
}

fn frame_to_baseline(frame: TelemetryFrame) -> TelemetryBaseline {
    TelemetryBaseline {
        view: frame.view,
        process: frame.process,
        upload_bps: frame.upload_bps,
        download_bps: frame.download_bps,
        sampled_at_ms: frame.sampled_at_ms,
        applied: None,
        internal: None,
    }
}

struct TelemetrySub {
    spec_tx: watch::Sender<Subscription>,
    receiver: watch::Receiver<Option<Result<TelemetryBaseline, String>>>,
    nudge: Arc<Notify>,
    handle: JoinHandle<()>,
    next_sub_id: u64,
}

impl Drop for TelemetrySub {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl TelemetrySub {
    fn spawn(
        log_socket: PathBuf,
        control_socket: Option<PathBuf>,
        expected_pid: u32,
        expected_boot_id: Option<String>,
        initial_topics: u8,
        initial_interval_ms: u64,
        notify: Arc<Notify>,
    ) -> Self {
        let initial_spec = Subscription {
            id: 1,
            interval_ms: initial_interval_ms.clamp(100, 5000),
            topics: initial_topics,
        };
        let (spec_tx, spec_rx) = watch::channel(initial_spec);
        let (sender, receiver) = watch::channel(None);
        let nudge = Arc::new(Notify::new());
        let task_nudge = nudge.clone();

        let handle = tokio::spawn(async move {
            let mut delay = INITIAL_RECONNECT_DELAY_MS;
            let log = log_socket
                .parent()
                .and_then(|p| crate::client::tui_log::Log::frontend(p).ok());
            let mut online = false;

            loop {
                let outcome: Result<()> = async {
                    let socket = control_socket
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("Core control socket unavailable"))?;
                    let identity = match &expected_boot_id {
                        Some(id) if !id.is_empty() => Identity {
                            version: astra_ipc::control::API_VERSION,
                            boot_id: id.clone(),
                            process: ProcessIdentity {
                                pid: expected_pid,
                                started: String::new(),
                            },
                            applied: None,
                        },
                        _ => {
                            let id = astra_ipc::control::identity(socket).await?;
                            anyhow::ensure!(
                                id.process.pid == expected_pid,
                                "Core PID mismatch ({} != {})",
                                id.process.pid,
                                expected_pid
                            );
                            id
                        }
                    };

                    let caps = control_stream::capabilities(socket, &identity)
                        .await
                        .unwrap_or(0);

                    if caps >= TYPED_STREAM_VERSION {
                        let (out_tx, mut out_rx) = watch::channel::<Option<Reading>>(None);
                        let stream_fut = control_stream::watch_telemetry_stream(
                            socket,
                            identity.clone(),
                            spec_rx.clone(),
                            out_tx,
                        );
                        tokio::pin!(stream_fut);

                        loop {
                            tokio::select! {
                                biased;
                                res = &mut stream_fut => {
                                    res?;
                                    return Ok(());
                                }
                                changed = out_rx.changed() => {
                                    if changed.is_err() {
                                        return Ok(());
                                    }
                                    if let Some(reading) = out_rx.borrow_and_update().clone() {
                                        if !online {
                                            if let Some(log) = &log {
                                                log.write("connection", "connected typed telemetry stream");
                                            }
                                            online = true;
                                        }
                                        delay = INITIAL_RECONNECT_DELAY_MS;
                                        sender.send_replace(Some(Ok(reading.baseline)));
                                        notify.notify_one();
                                    }
                                }
                                _ = task_nudge.notified() => {
                                    if let Ok(Ok(view)) = tokio::time::timeout(
                                        Duration::from_secs(2),
                                        crate::client::core_link::runtime_view(
                                            socket,
                                            expected_pid,
                                            &identity.boot_id,
                                        ),
                                    )
                                    .await
                                    {
                                        let mut baseline = out_rx
                                            .borrow()
                                            .as_ref()
                                            .map(|r| r.baseline.clone())
                                            .unwrap_or_default();
                                        baseline.view = view;
                                        sender.send_replace(Some(Ok(baseline)));
                                        notify.notify_one();
                                    }
                                }
                            }
                        }
                    } else {
                        // Fallback for older Core (< TYPED_STREAM_VERSION): try legacy WatchTelemetry,
                        // and if unsupported, fall back to single-shot runtime_view polling.
                        let interval_ms = spec_rx.borrow().interval_ms.clamp(100, 5000);
                        match crate::client::core_link::watch_telemetry(
                            socket,
                            expected_pid,
                            &identity.boot_id,
                            interval_ms,
                        )
                        .await
                        {
                            Ok(mut stream) => {
                                if !online {
                                    if let Some(log) = &log {
                                        log.write("connection", "connected legacy telemetry stream");
                                    }
                                    online = true;
                                }
                                delay = INITIAL_RECONNECT_DELAY_MS;
                                let mut previous: Option<TelemetryFrame> = None;
                                loop {
                                    let current_interval =
                                        spec_rx.borrow().interval_ms.clamp(100, 5000);
                                    tokio::select! {
                                        biased;
                                        _ = task_nudge.notified() => {
                                            if let Ok(Ok(view)) = tokio::time::timeout(
                                                Duration::from_secs(2),
                                                crate::client::core_link::runtime_view(
                                                    socket,
                                                    expected_pid,
                                                    &identity.boot_id,
                                                ),
                                            )
                                            .await
                                            {
                                                let mut frame = previous.clone().unwrap_or_default();
                                                frame.view = view;
                                                previous = Some(frame.clone());
                                                sender.send_replace(Some(Ok(frame_to_baseline(frame))));
                                                notify.notify_one();
                                            }
                                        }
                                        next = tokio::time::timeout(
                                            Duration::from_millis(current_interval.saturating_add(5000)),
                                            stream.next(),
                                        ) => {
                                            let frame = next
                                                .map_err(|_| anyhow::anyhow!("WatchTelemetry timed out"))??;
                                            anyhow::ensure!(
                                                frame.view.snapshot.pid == expected_pid,
                                                "Core PID changed during WatchTelemetry"
                                            );
                                            previous = Some(frame.clone());
                                            sender.send_replace(Some(Ok(frame_to_baseline(frame))));
                                            notify.notify_one();
                                        }
                                    }
                                }
                            }
                            Err(_) => {
                                // Single-shot runtime_view fallback.
                                loop {
                                    let view = tokio::time::timeout(
                                        Duration::from_secs(3),
                                        crate::client::core_link::runtime_view(
                                            socket,
                                            expected_pid,
                                            &identity.boot_id,
                                        ),
                                    )
                                    .await
                                    .map_err(|_| anyhow::anyhow!("runtime_view timed out"))??;
                                    anyhow::ensure!(
                                        view.snapshot.pid == expected_pid,
                                        "Core PID changed during runtime_view"
                                    );
                                    if !online {
                                        if let Some(log) = &log {
                                            log.write("connection", "connected runtime_view fallback");
                                        }
                                        online = true;
                                    }
                                    delay = INITIAL_RECONNECT_DELAY_MS;
                                    let baseline = TelemetryBaseline {
                                        view,
                                        ..Default::default()
                                    };
                                    sender.send_replace(Some(Ok(baseline)));
                                    notify.notify_one();
                                    let sleep_ms = spec_rx.borrow().interval_ms.clamp(100, 5000);
                                    tokio::select! {
                                        _ = tokio::time::sleep(Duration::from_millis(sleep_ms)) => {}
                                        _ = task_nudge.notified() => {}
                                    }
                                }
                            }
                        }
                    }
                }
                .await;

                if online {
                    if let Some(log) = &log {
                        log.write("connection", "disconnected core telemetry stream; reconnecting");
                    }
                    online = false;
                }
                if let Err(error) = outcome {
                    sender.send_replace(Some(Err(format!("连接中断，自动重连：{error:#}"))));
                    notify.notify_one();
                }
                let mut nudged = false;
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(delay)) => {}
                    _ = task_nudge.notified() => { nudged = true; }
                }
                delay = if nudged {
                    INITIAL_RECONNECT_DELAY_MS
                } else {
                    (delay * 2).min(MAX_RECONNECT_DELAY_MS)
                };
            }
        });

        Self {
            spec_tx,
            receiver,
            nudge,
            handle,
            next_sub_id: 2,
        }
    }

    fn update_subscription(&mut self, topics: u8, interval_ms: u64) {
        let clamped = interval_ms.clamp(100, 5000);
        let current = *self.spec_tx.borrow();
        if current.topics == topics && current.interval_ms == clamped {
            return;
        }
        let next = Subscription {
            id: self.next_sub_id,
            interval_ms: clamped,
            topics,
        };
        self.next_sub_id = self.next_sub_id.saturating_add(1);
        let _ = self.spec_tx.send(next);
    }

    fn take(&mut self) -> Option<Result<TelemetryBaseline, String>> {
        if self.receiver.has_changed().unwrap_or(false) {
            self.receiver.borrow_and_update().clone()
        } else {
            None
        }
    }

    fn nudge(&self) {
        self.nudge.notify_one();
    }
}

/// Unified declarative client data layer encapsulating management and core telemetry subscriptions.
pub struct DataLayer {
    pub ready: bool,
    socket: PathBuf,
    demand: DataDemand,
    list: Feed<RowsSnapshot>,
    events_rx: tokio::sync::mpsc::UnboundedReceiver<v2::Event>,
    runtime: Option<(RuntimeKey, TelemetrySub)>,
    latest_instances: Option<RowsSnapshot>,
    latest_telemetry: Option<TelemetryBaseline>,
    latest_internal: Option<InternalSnapshot>,
    pending_telemetry_delivery: bool,
    metadata: Option<(String, JoinHandle<operations::Metadata>)>,
    metadata_time: Instant,
    program_info: Option<JoinHandle<Result<v2::ProgramInfo, String>>>,
    local_info: Option<JoinHandle<Result<v2::ProgramInfo, String>>>,
    list_online: bool,
    notify: Arc<Notify>,
    targets: Arc<Mutex<NudgeTargets>>,
    local_build: astra_platform::program_info::BuildInfo,
}

impl Drop for DataLayer {
    fn drop(&mut self) {
        let key = Arc::as_ptr(&self.notify) as usize;
        if let Ok(mut map) = nudge_registry().lock() {
            if let Some(entries) = map.get_mut(&key) {
                entries.retain(|entry| {
                    entry
                        .upgrade()
                        .is_some_and(|arc| !Arc::ptr_eq(&arc, &self.targets))
                });
                if entries.is_empty() {
                    map.remove(&key);
                }
            }
        }
        if let Some((_, task)) = &self.metadata {
            task.abort();
        }
        if let Some(task) = &self.program_info {
            task.abort();
        }
        if let Some(task) = &self.local_info {
            task.abort();
        }
    }
}

impl DataLayer {
    pub fn new(socket: &Path, notify: Arc<Notify>) -> Self {
        let (events_tx, events_rx) = tokio::sync::mpsc::unbounded_channel();
        let list = Feed::instances_with_events(socket.into(), notify.clone(), Some(events_tx));
        let targets = Arc::new(Mutex::new(NudgeTargets {
            list: list.nudge_weak(),
            runtime: None,
        }));
        let key = Arc::as_ptr(&notify) as usize;
        {
            let mut map = nudge_registry().lock().unwrap();
            let entries = map.entry(key).or_default();
            entries.retain(|entry| entry.strong_count() > 0);
            entries.push(Arc::downgrade(&targets));
        }
        Self {
            ready: false,
            socket: socket.into(),
            demand: DataDemand::default(),
            list,
            events_rx,
            runtime: None,
            latest_instances: None,
            latest_telemetry: None,
            latest_internal: None,
            pending_telemetry_delivery: false,
            metadata: None,
            metadata_time: Instant::now() - Duration::from_secs(3),
            program_info: None,
            local_info: None,
            list_online: false,
            notify,
            targets,
            local_build: astra_platform::build_info!(),
        }
    }

    pub fn with_local_build_info(
        mut self,
        build: astra_platform::program_info::BuildInfo,
    ) -> Self {
        self.local_build = build;
        self
    }

    pub fn demand(&self) -> DataDemand {
        self.demand
    }

    pub fn set_demand(&mut self, demand: DataDemand) {
        let was_paused = self.demand.paused;
        let sub_changed = demand.telemetry_topics != self.demand.telemetry_topics
            || demand.telemetry_interval_ms != self.demand.telemetry_interval_ms;
        self.demand = demand;

        if sub_changed {
            if let Some((_, sub)) = &mut self.runtime {
                sub.update_subscription(demand.telemetry_topics, demand.telemetry_interval_ms);
            }
        }

        if was_paused && !demand.paused && self.pending_telemetry_delivery {
            self.notify.notify_one();
        }
    }

    pub fn nudge(&self) {
        self.list.nudge();
        if let Some((_, sub)) = &self.runtime {
            sub.nudge();
        }
    }

    pub fn latest_instances(&self) -> Option<&RowsSnapshot> {
        self.latest_instances.as_ref()
    }

    pub fn latest_telemetry(&self) -> Option<&TelemetryBaseline> {
        self.latest_telemetry.as_ref()
    }

    pub fn latest_internal(&self) -> Option<&InternalSnapshot> {
        self.latest_internal.as_ref()
    }

    pub async fn poll(&mut self, ui: &mut Client) -> PollUpdate {
        let mut update = PollUpdate::default();
        if self.demand.instances {
            if let Some(result) = self.list.take() {
                update.changed = true;
                match result {
                    Ok(snapshot) => {
                        let was_offline = !self.list_online;
                        self.ready = true;
                        if !self.list_online {
                            ui.refresh_program_info();
                        }
                        self.list_online = true;
                        self.latest_instances = Some(snapshot.clone());
                        ui.runtime.manager_error.clear();
                        ui.update_rows(snapshot);
                        if was_offline && ui.active_core().and_then(|r| r.pid).is_none() {
                            ui.runtime.error.clear();
                        }
                    }
                    Err(error) => {
                        self.list_online = false;
                        if ui.program_info.data.is_some() {
                            ui.program_info.error = Some(error.clone());
                        }
                        ui.runtime.manager_error = error.clone();
                        if ui.active_core().and_then(|r| r.pid).is_none() {
                            ui.runtime.error = error;
                        }
                    }
                }
            }
            while let Ok(event) = self.events_rx.try_recv() {
                update.changed = true;
                if let Some(payload) = event.payload {
                    match payload {
                        v2::EventPayload::DualExit(status) => {
                            if ui
                                .active_core()
                                .is_some_and(|r| r.instance.name == status.instance)
                            {
                                ui.runtime.dual_exit = Some(status);
                            }
                        }
                        v2::EventPayload::TaskProgress { message, .. } => {
                            ui.tasks.notice_message(&message);
                        }
                        v2::EventPayload::SubscriptionSynced { instance, count } => {
                            ui.tasks.notice_message(&crate::client::tr!(
                                "Subscription synced for {} ({} nodes)",
                                instance,
                                count
                            ));
                        }
                        v2::EventPayload::HealthChanged { instance } => {
                            if ui.active_core().is_some_and(|r| r.instance.name == instance) {
                                ui.doctor.error = None;
                            }
                        }
                        v2::EventPayload::ProfileState { .. }
                        | v2::EventPayload::Diagnostics(_) => {}
                    }
                }
            }
        }

        update.changed |= self.poll_program_info(ui).await;

        let key = ui.active_core().and_then(|r| {
            r.pid.map(|pid| {
                let details = ui.details.get(&r.instance.name);
                (
                    r.instance.name.clone(),
                    pid,
                    details.and_then(|d| d.control_socket.clone()),
                    details.and_then(|d| d.boot_id.clone()),
                )
            })
        });
        if key.as_ref() != self.runtime.as_ref().map(|(key, _)| key) {
            if self.runtime.as_ref().zip(key.as_ref()).is_some_and(
                |(((old_name, old_pid, _, old_boot), _), (new_name, new_pid, _, new_boot))| {
                    old_name == new_name && (old_pid != new_pid || old_boot != new_boot)
                },
            ) {
                update.host_restarted = true;
            }
            self.latest_telemetry = None;
            self.latest_internal = None;
            self.pending_telemetry_delivery = false;
            self.runtime = key.map(|key| {
                let (_, pid, ref control_socket, ref boot_id) = key;
                let sub = TelemetrySub::spawn(
                    self.socket.clone(),
                    control_socket.clone(),
                    pid,
                    boot_id.clone(),
                    self.demand.telemetry_topics,
                    self.demand.telemetry_interval_ms,
                    self.notify.clone(),
                );
                (key, sub)
            });
            self.targets.lock().unwrap().runtime = self
                .runtime
                .as_ref()
                .map(|(_, sub)| Arc::downgrade(&sub.nudge));
            ui.reset_runtime_identity();
            update.live_reset = true;
        }

        if let Some(((name, pid, _, _), sub)) = &mut self.runtime {
            if let Some(result) = sub.take() {
                match result {
                    Ok(baseline) if baseline.view.snapshot.pid == *pid => {
                        if let Some(internal) = &baseline.internal {
                            self.latest_internal = Some(internal.clone());
                        }
                        self.latest_telemetry = Some(baseline.clone());
                        if self.demand.paused {
                            self.pending_telemetry_delivery = true;
                        } else {
                            self.pending_telemetry_delivery = false;
                            ui.accept_telemetry_frame(name.clone(), baseline_to_frame(&baseline));
                            update.changed = true;
                            update.runtime_updated = true;
                        }
                    }
                    Ok(_) => {
                        ui.runtime_disconnected(t("Runtime identity changed").into());
                        update.changed = true;
                    }
                    Err(error) => {
                        ui.runtime_disconnected(error);
                        update.changed = true;
                    }
                }
            } else if !self.demand.paused && self.pending_telemetry_delivery {
                self.pending_telemetry_delivery = false;
                if let Some(baseline) = self.latest_telemetry.as_ref() {
                    if baseline.view.snapshot.pid == *pid {
                        ui.accept_telemetry_frame(name.clone(), baseline_to_frame(baseline));
                        update.changed = true;
                        update.runtime_updated = true;
                    }
                }
            }
        }

        if self
            .metadata
            .as_ref()
            .is_some_and(|(_, task)| task.is_finished())
        {
            let (name, task) = self.metadata.take().unwrap();
            update.changed = true;
            if let Ok(metadata) = task.await {
                if ui.editor.as_ref().is_some_and(|e| e.name == name)
                    || ui.node_editor.as_ref().is_some_and(|e| e.name == name)
                    || ui.rule_editor.as_ref().is_some_and(|e| e.name == name)
                {
                    metadata.apply(ui);
                }
            }
        }
        if self.metadata.is_none() && self.metadata_time.elapsed() > Duration::from_secs(2) {
            if let Some(target) = operations::metadata_target(ui) {
                let name = target.name.clone();
                let socket = self.socket.clone();
                let notify = self.notify.clone();
                self.metadata = Some((
                    name,
                    tokio::task::spawn_local(async move {
                        let result = operations::metadata(&socket, target).await;
                        notify.notify_one();
                        result
                    }),
                ));
                self.metadata_time = Instant::now();
            }
        }
        update
    }

    async fn poll_program_info(&mut self, ui: &mut Client) -> bool {
        let mut changed = false;
        if self
            .local_info
            .as_ref()
            .is_some_and(|task| task.is_finished())
        {
            let result = self.local_info.take().unwrap().await;
            match result {
                Ok(Ok(info)) => {
                    ui.program_info.local = Some(info);
                    ui.program_info.local_error = None;
                }
                Ok(Err(error)) => ui.program_info.local_error = Some(error),
                Err(error) => ui.program_info.local_error = Some(error.to_string()),
            }
            changed = true;
        }
        if self
            .program_info
            .as_ref()
            .is_some_and(|task| task.is_finished())
        {
            let result = self.program_info.take().unwrap().await;
            ui.program_info.loading = false;
            match result {
                Ok(Ok(info)) => {
                    ui.program_info.data = Some(info);
                    ui.program_info.error = None;
                }
                Ok(Err(error)) => ui.program_info.error = Some(error),
                Err(error) => ui.program_info.error = Some(error.to_string()),
            }
            changed = true;
        }
        if ui.page != navigation::SETTINGS {
            return changed;
        }
        if self.local_info.is_none()
            && ui.program_info.local.is_none()
            && (ui.program_info.local_error.is_none() || ui.program_info.refresh)
        {
            ui.program_info.local_error = None;
            let notify = self.notify.clone();
            let build = self.local_build.clone();
            self.local_info = Some(tokio::spawn(async move {
                let result =
                    tokio::task::spawn_blocking(move || v2::ProgramInfo::collect(build, vec![]))
                        .await
                        .map_err(|error| error.to_string());
                notify.notify_one();
                result
            }));
            changed = true;
        }
        if ui.program_info.refresh {
            ui.program_info.refresh = false;
            ui.program_info.loading = true;
            ui.program_info.error = None;
            if let Some(task) = self.program_info.take() {
                task.abort();
            }
            let socket = self.socket.clone();
            let notify = self.notify.clone();
            self.program_info = Some(tokio::spawn(async move {
                use v2::{Query, RequestBody, ResponseBody};
                let result = async {
                    let response = tokio::time::timeout(
                        Duration::from_secs(3),
                        request(&socket, RequestBody::Query(Query::ProgramInfo)),
                    )
                    .await
                    .map_err(|error| error.to_string())?
                    .map_err(|error| format!("{error:#}"))?;
                    match response {
                        ResponseBody::ProgramInfo(info) => Ok(info),
                        _ => Err("Manager did not return program information".to_owned()),
                    }
                }
                .await;
                notify.notify_one();
                result
            }));
            changed = true;
        }
        changed
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        list: Feed<RowsSnapshot>,
        rt_rx: watch::Receiver<Option<Result<TelemetryBaseline, String>>>,
        runtime_key: (String, u32),
        notify: Arc<Notify>,
    ) -> Self {
        let (_events_tx, events_rx) = tokio::sync::mpsc::unbounded_channel();
        let (spec_tx, _) = watch::channel(Subscription {
            id: 1,
            interval_ms: 500,
            topics: topics::FULL,
        });
        let sub = TelemetrySub {
            spec_tx,
            receiver: rt_rx,
            nudge: Arc::new(Notify::new()),
            handle: tokio::spawn(std::future::pending()),
            next_sub_id: 2,
        };
        Self {
            ready: false,
            socket: PathBuf::from("/unused-data-layer-test.sock"),
            demand: DataDemand::default(),
            list,
            events_rx,
            runtime: Some(((runtime_key.0, runtime_key.1, None, None), sub)),
            latest_instances: None,
            latest_telemetry: None,
            latest_internal: None,
            pending_telemetry_delivery: false,
            metadata: Some((
                String::new(),
                tokio::spawn(std::future::pending()),
            )),
            metadata_time: Instant::now(),
            program_info: Some(tokio::spawn(std::future::pending())),
            local_info: Some(tokio::spawn(std::future::pending())),
            list_online: true,
            notify,
            targets: Arc::new(Mutex::new(NudgeTargets::default())),
            local_build: astra_platform::build_info!(),
        }
    }
}

#[cfg(test)]
#[path = "test/data_layer_test.rs"]
mod tests;
