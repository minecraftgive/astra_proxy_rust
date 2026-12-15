//! Bounded reconnecting v2 subscriptions with injected frontend wake-ups.
use crate::client::protocol::*;
use anyhow::Result;
use std::{
    path::PathBuf,
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{
    sync::{watch, Notify},
    task::JoinHandle,
};

const INITIAL_RECONNECT_DELAY_MS: u64 = 50;
const MAX_RECONNECT_DELAY_MS: u64 = 2000;

pub struct Feed<T> {
    receiver: watch::Receiver<Option<Result<T, String>>>,
    nudge: Arc<Notify>,
    handle: JoinHandle<()>,
}

impl<T> Drop for Feed<T> {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl<T> Feed<T> {
    pub fn nudge(&self) {
        self.nudge.notify_one();
    }

    pub(crate) fn nudge_weak(&self) -> Weak<Notify> {
        Arc::downgrade(&self.nudge)
    }
}

#[cfg(test)]
impl<T: Clone + Send + Sync + 'static> Feed<T> {
    pub(crate) fn from_test_receiver(receiver: watch::Receiver<Option<Result<T, String>>>) -> Self {
        Self {
            receiver,
            nudge: Arc::new(Notify::new()),
            handle: tokio::spawn(std::future::pending()),
        }
    }

    fn spawn(
        socket: PathBuf,
        label: &'static str,
        interval: Duration,
        notify: Arc<Notify>,
        same: fn(&T, &T) -> bool,
        poll: impl Fn(&PathBuf) -> futures_util::future::BoxFuture<'_, Result<T>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        let (sender, receiver) = watch::channel(None);
        let nudge = Arc::new(Notify::new());
        let task_nudge = nudge.clone();
        let handle = tokio::spawn(async move {
            let mut delay = INITIAL_RECONNECT_DELAY_MS;
            let mut previous: Option<T> = None;
            let log = socket
                .parent()
                .and_then(|p| crate::client::tui_log::Log::frontend(p).ok());
            let mut online = false;
            if let Some(log) = &log {
                log.write("connection", &format!("connecting {label}"));
            }
            loop {
                match tokio::time::timeout(Duration::from_secs(7), poll(&socket)).await {
                    Ok(Ok(value)) => {
                        if !online {
                            if let Some(log) = &log {
                                log.write("connection", &format!("connected {label}"));
                            }
                            online = true;
                        }
                        if !previous.as_ref().is_some_and(|old| same(old, &value)) {
                            previous = Some(value.clone());
                            sender.send_replace(Some(Ok(value)));
                            notify.notify_one();
                        }
                        delay = INITIAL_RECONNECT_DELAY_MS;
                        tokio::select! {
                            _ = tokio::time::sleep(interval) => {}
                            _ = task_nudge.notified() => {}
                        }
                        continue;
                    }
                    Ok(Err(error)) => {
                        previous = None;
                        if online {
                            if let Some(log) = &log {
                                log.write(
                                    "connection",
                                    &format!("disconnected {label}; reconnecting"),
                                );
                            }
                            online = false;
                        }
                        sender.send_replace(Some(Err(format!("连接中断，自动重连：{error:#}"))));
                        notify.notify_one();
                    }
                    Err(_) => {
                        previous = None;
                        if online {
                            if let Some(log) = &log {
                                log.write(
                                    "connection",
                                    &format!("disconnected {label}; reconnecting"),
                                );
                            }
                            online = false;
                        }
                        sender.send_replace(Some(Err("连接中断，自动重连：timed out".into())));
                        notify.notify_one();
                    }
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
            receiver,
            nudge,
            handle,
        }
    }
}

impl<T: Clone + Send + Sync + 'static> Feed<T> {
    pub fn take(&mut self) -> Option<Result<T, String>> {
        if self.receiver.has_changed().unwrap_or(false) {
            self.receiver.borrow_and_update().clone()
        } else {
            None
        }
    }
}

fn option_eq<T>(a: &Option<T>, b: &Option<T>, eq: impl FnOnce(&T, &T) -> bool) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

fn slice_eq<T>(a: &[T], b: &[T], mut eq: impl FnMut(&T, &T) -> bool) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| eq(x, y))
}

fn details_eq(a: &v2::InstanceDetails, b: &v2::InstanceDetails) -> bool {
    a.auto_start == b.auto_start
        && a.inbound_takeover == b.inbound_takeover
        && option_eq(&a.network_recovery, &b.network_recovery, |x, y| {
            x.state == y.state
                && x.timestamp_ms == y.timestamp_ms
                && x.message == y.message
                && x.journal == y.journal
                && x.boot_id == y.boot_id
        })
        && a.modes == b.modes
        && a.listeners == b.listeners
        && a.outbounds == b.outbounds
        && a.outbound_count == b.outbound_count
        && a.rules == b.rules
        && a.log_level == b.log_level
        && a.config_unavailable == b.config_unavailable
        && a.diagnostics_supported == b.diagnostics_supported
        && a.node_tags_supported == b.node_tags_supported
        && a.explanation_supported == b.explanation_supported
        && a.subscription_nodes_supported == b.subscription_nodes_supported
        && a.runtime_supported == b.runtime_supported
        && a.elevation_supported == b.elevation_supported
        && a.control_socket == b.control_socket
        && a.boot_id == b.boot_id
}

fn rows_snapshot_eq(a: &RowsSnapshot, b: &RowsSnapshot) -> bool {
    a.rows == b.rows
        && option_eq(&a.details, &b.details, |da, db| {
            da.len() == db.len()
                && da
                    .iter()
                    .all(|(k, va)| db.get(k).is_some_and(|vb| details_eq(va, vb)))
        })
}

fn chain_path_eq(a: &astra_model::runtime::ChainPath, b: &astra_model::runtime::ChainPath) -> bool {
    slice_eq(&a.hops, &b.hops, |x, y| {
        x.name == y.name && x.protocol == y.protocol
    }) && a.groups == b.groups
        && a.status == b.status
        && a.issue == b.issue
}

fn runtime_view_eq(
    a: &astra_model::runtime::RuntimeView,
    b: &astra_model::runtime::RuntimeView,
) -> bool {
    let (sa, sb) = (&a.snapshot, &b.snapshot);
    let snapshot_eq = sa.pid == sb.pid
        && sa.mode == sb.mode
        && sa.system_proxy == sb.system_proxy
        && sa.tun == sb.tun
        && sa.allow_lan == sb.allow_lan
        && sa.upload == sb.upload
        && sa.download == sb.download
        && sa.proxy_upload == sb.proxy_upload
        && sa.proxy_download == sb.proxy_download
        && sa.active == sb.active
        && sa.total == sb.total
        && sa.truncated == sb.truncated
        && slice_eq(&sa.connections, &sb.connections, |x, y| {
            x.id == y.id
                && x.source == y.source
                && x.host == y.host
                && x.port == y.port
                && x.network == y.network
                && x.inbound == y.inbound
                && x.outbound == y.outbound
                && x.upload == y.upload
                && x.download == y.download
                && x.elapsed_ms == y.elapsed_ms
                && x.process == y.process
        })
        && slice_eq(&sa.groups, &sb.groups, |x, y| {
            x.name == y.name
                && x.mode == y.mode
                && x.selected == y.selected
                && x.testing == y.testing
                && slice_eq(&x.members, &y.members, |m, n| {
                    m.name == n.name && m.delay_ms == n.delay_ms && m.alive == n.alive
                })
        });
    snapshot_eq
        && option_eq(&a.telemetry, &b.telemetry, |ta, tb| {
            ta.host_boot_id == tb.host_boot_id
                && ta.active_generation == tb.active_generation
                && ta.ingress_paused == tb.ingress_paused
                && ta.sample_sequence == tb.sample_sequence
                && ta.sample_elapsed_ms == tb.sample_elapsed_ms
                && ta.sample_age_ms == tb.sample_age_ms
                && ta.coverage == tb.coverage
                && slice_eq(&ta.generations, &tb.generations, |x, y| {
                    x.generation == y.generation
                        && x.sample_age_ms == y.sample_age_ms
                        && x.healthy == y.healthy
                })
                && ta.connection_generations == tb.connection_generations
                && option_eq(&ta.traffic, &tb.traffic, |x, y| {
                    x.nodes == y.nodes
                        && x.history_error == y.history_error
                        && x.selected_node == y.selected_node
                })
                && option_eq(&ta.dns, &tb.dns, |x, y| {
                    x.truncated == y.truncated
                        && slice_eq(&x.records, &y.records, |p, q| {
                            p.resolver == q.resolver
                                && p.id == q.id
                                && p.timestamp_ms == q.timestamp_ms
                                && p.domain == q.domain
                                && p.query_type == q.query_type
                                && p.source == q.source
                                && p.upstream == q.upstream
                                && p.status == q.status
                                && p.answers == q.answers
                                && p.answers_truncated == q.answers_truncated
                                && p.duration_us == q.duration_us
                                && p.error == q.error
                        })
                })
                && ta.dns_resolver == tb.dns_resolver
                && ta.egress == tb.egress
                && option_eq(&ta.chains, &tb.chains, |x, y| {
                    x.connections.len() == y.connections.len()
                        && x.connections
                            .iter()
                            .all(|(k, v)| y.connections.get(k).is_some_and(|w| chain_path_eq(v, w)))
                        && x.previews.len() == y.previews.len()
                        && x.previews
                            .iter()
                            .all(|(k, v)| y.previews.get(k).is_some_and(|w| chain_path_eq(v, w)))
                })
        })
}

fn telemetry_frame_eq(
    a: &astra_model::runtime::TelemetryFrame,
    b: &astra_model::runtime::TelemetryFrame,
) -> bool {
    a.sampled_at_ms == b.sampled_at_ms
        && a.upload_bps == b.upload_bps
        && a.download_bps == b.download_bps
        && a.process == b.process
        && runtime_view_eq(&a.view, &b.view)
}

const EVENTS_LONG_POLL_WAIT_MS: u64 = 25_000;

impl Feed<RowsSnapshot> {
    pub fn instances(socket: PathBuf, notify: Arc<Notify>) -> Self {
        Self::instances_with_events(socket, notify, None)
    }

    pub fn instances_with_events(
        socket: PathBuf,
        notify: Arc<Notify>,
        events_tx: Option<tokio::sync::mpsc::UnboundedSender<v2::Event>>,
    ) -> Self {
        let (sender, receiver) = watch::channel(None);
        let nudge = Arc::new(Notify::new());
        let task_nudge = nudge.clone();
        let handle = tokio::spawn(async move {
            let mut delay = INITIAL_RECONNECT_DELAY_MS;
            let mut previous: Option<RowsSnapshot> = None;
            let mut cursor: Option<u64> = None;
            let mut consecutive_failures: u32 = 0;
            let mut ever_connected = false;
            let log = socket
                .parent()
                .and_then(|p| crate::client::tui_log::Log::frontend(p).ok());
            let mut online = false;
            if let Some(log) = &log {
                log.write("connection", "connecting instance state (events)");
            }
            loop {
                // Step 1: Fetch full Instances snapshot on initial connect, resync, or after ProfileState/nudge.
                let snapshot = match tokio::time::timeout(
                    Duration::from_secs(7),
                    query(&socket, v2::Query::Instances),
                )
                .await
                {
                    Ok(Ok(v2::ResponseBody::Instances(items))) => Ok(rows_from_v2(items)),
                    Ok(Ok(other)) => Err(anyhow::anyhow!("Expected instances, received {other:?}")),
                    Ok(Err(err)) => Err(err),
                    Err(_) => Err(anyhow::anyhow!("timed out")),
                };
                match snapshot {
                    Ok(value) => {
                        consecutive_failures = 0;
                        ever_connected = true;
                        if !online {
                            if let Some(log) = &log {
                                log.write("connection", "connected instance state (events)");
                            }
                            online = true;
                        }
                        if !previous.as_ref().is_some_and(|old| rows_snapshot_eq(old, &value)) {
                            previous = Some(value.clone());
                            sender.send_replace(Some(Ok(value)));
                            notify.notify_one();
                        }
                        delay = INITIAL_RECONNECT_DELAY_MS;
                    }
                    Err(error) => {
                        previous = None;
                        cursor = None;
                        consecutive_failures = consecutive_failures.saturating_add(1);
                        if online {
                            if let Some(log) = &log {
                                log.write(
                                    "connection",
                                    "disconnected instance state; reconnecting",
                                );
                            }
                            online = false;
                        }
                        if !ever_connected || consecutive_failures >= 2 {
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
                        continue;
                    }
                }

                // Step 2: Long-poll `Query::Events { cursor, wait_ms: 25_000 }` until a state-changing
                // event, `resync_required`, or local `nudge` requires a snapshot refresh.
                loop {
                    let current_cursor = cursor.unwrap_or(0);
                    let batch = tokio::select! {
                        biased;
                        _ = task_nudge.notified() => {
                            // Local mutation completed; immediately re-sync Instances.
                            break;
                        }
                        result = events(&socket, current_cursor, EVENTS_LONG_POLL_WAIT_MS) => result,
                    };
                    match batch {
                        Ok(batch) => {
                            consecutive_failures = 0;
                            ever_connected = true;
                            cursor = Some(batch.cursor);
                            let mut refresh_instances = batch.resync_required;
                            for event in batch.events {
                                if matches!(
                                    event.payload,
                                    Some(
                                        v2::EventPayload::ProfileState { .. }
                                            | v2::EventPayload::SubscriptionSynced { .. }
                                    )
                                ) {
                                    refresh_instances = true;
                                }
                                if let Some(tx) = &events_tx {
                                    let _ = tx.send(event);
                                    notify.notify_one();
                                }
                            }
                            if refresh_instances {
                                break;
                            }
                        }
                        Err(error) => {
                            // Fallback cleanly if connected to an older manager or transient disconnect.
                            previous = None;
                            cursor = None;
                            consecutive_failures = consecutive_failures.saturating_add(1);
                            if online {
                                if let Some(log) = &log {
                                    log.write(
                                        "connection",
                                        "disconnected event stream; reconnecting",
                                    );
                                }
                                online = false;
                            }
                            if !ever_connected || consecutive_failures >= 2 {
                                sender.send_replace(Some(Err(format!(
                                    "连接中断，自动重连：{error:#}"
                                ))));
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
                            break;
                        }
                    }
                }
            }
        });
        Self {
            receiver,
            nudge,
            handle,
        }
    }
}

impl Feed<astra_model::runtime::TelemetryFrame> {
    pub fn telemetry(
        log_socket: PathBuf,
        control_socket: Option<PathBuf>,
        expected_pid: u32,
        expected_boot_id: Option<String>,
        interval_ms: u64,
        notify: Arc<Notify>,
    ) -> Self {
        let (sender, receiver) = watch::channel(None);
        let nudge = Arc::new(Notify::new());
        let task_nudge = nudge.clone();
        let interval_ms = interval_ms.clamp(100, 5000);
        let handle = tokio::spawn(async move {
            let mut delay = INITIAL_RECONNECT_DELAY_MS;
            let mut previous: Option<astra_model::runtime::TelemetryFrame> = None;
            let log = log_socket
                .parent()
                .and_then(|p| crate::client::tui_log::Log::frontend(p).ok());
            let mut online = false;
            loop {
                let outcome: Result<()> = async {
                    let socket = control_socket
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("Core control socket unavailable"))?;
                    let boot_id = match &expected_boot_id {
                        Some(id) if !id.is_empty() => id.clone(),
                        _ => {
                            let identity = astra_ipc::control::identity(socket).await?;
                            anyhow::ensure!(
                                identity.process.pid == expected_pid,
                                "Core PID mismatch ({} != {})",
                                identity.process.pid,
                                expected_pid
                            );
                            identity.boot_id
                        }
                    };
                    let mut stream = crate::client::core_link::watch_telemetry(
                        socket,
                        expected_pid,
                        &boot_id,
                        interval_ms,
                    )
                    .await?;
                    if !online {
                        if let Some(log) = &log {
                            log.write("connection", "connected core telemetry stream");
                        }
                        online = true;
                    }
                    delay = INITIAL_RECONNECT_DELAY_MS;
                    loop {
                        tokio::select! {
                            biased;
                            _ = task_nudge.notified() => {
                                // Pull an immediate view on local nudge so UI updates without waiting for the next tick.
                                if let Ok(frame_res) = tokio::time::timeout(
                                    Duration::from_secs(2),
                                    crate::client::core_link::runtime_view(socket, expected_pid, &boot_id),
                                ).await {
                                    if let Ok(view) = frame_res {
                                        let mut frame = previous.clone().unwrap_or_default();
                                        frame.view = view;
                                        if !previous.as_ref().is_some_and(|old| telemetry_frame_eq(old, &frame)) {
                                            previous = Some(frame.clone());
                                            sender.send_replace(Some(Ok(frame)));
                                            notify.notify_one();
                                        }
                                    }
                                }
                            }
                            next = tokio::time::timeout(
                                Duration::from_millis(interval_ms.saturating_add(5000)),
                                stream.next(),
                            ) => {
                                let frame = next.map_err(|_| anyhow::anyhow!("WatchTelemetry timed out"))??;
                                anyhow::ensure!(
                                    frame.view.snapshot.pid == expected_pid,
                                    "Core PID changed during WatchTelemetry"
                                );
                                if !previous.as_ref().is_some_and(|old| telemetry_frame_eq(old, &frame)) {
                                    previous = Some(frame.clone());
                                    sender.send_replace(Some(Ok(frame)));
                                    notify.notify_one();
                                }
                            }
                        }
                    }
                }
                .await;
                previous = None;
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
            receiver,
            nudge,
            handle,
        }
    }
}

pub(crate) use crate::client::data_layer::nudge;

#[derive(Default)]
pub struct PollUpdate {
    pub changed: bool,
    pub host_restarted: bool,
    pub live_reset: bool,
    pub runtime_updated: bool,
}

/// Backward-compatible wrapper delegating to [`crate::client::data_layer::DataLayer`].
pub struct Feeds {
    pub ready: bool,
    layer: crate::client::data_layer::DataLayer,
}

impl Feeds {
    pub fn new(socket: &std::path::Path, notify: Arc<Notify>) -> Self {
        Self {
            ready: false,
            layer: crate::client::data_layer::DataLayer::new(socket, notify),
        }
    }

    pub fn nudge(&self) {
        self.layer.nudge();
    }

    pub fn with_local_build_info(mut self, build: astra_platform::program_info::BuildInfo) -> Self {
        self.layer = self.layer.with_local_build_info(build);
        self
    }

    pub fn layer(&self) -> &crate::client::data_layer::DataLayer {
        &self.layer
    }

    pub fn layer_mut(&mut self) -> &mut crate::client::data_layer::DataLayer {
        &mut self.layer
    }

    pub async fn poll(&mut self, ui: &mut crate::client::state::Client) -> PollUpdate {
        let demand = crate::client::data_layer::DataDemand::for_view(
            ui.page,
            ui.activity.subview,
            ui.overlays.monitor.is_some(),
            crate::client::bootstrap::UI_REFRESH_INTERVAL.as_millis() as u64,
            ui.overlays.refresh_paused,
        );
        self.layer.set_demand(demand);
        let update = self.layer.poll(ui).await;
        self.ready = self.layer.ready;
        update
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    #[tokio::test]
    async fn feed_nudge_wakes_sleeping_poll_immediately() {
        let calls = Arc::new(AtomicUsize::new(0));
        let notify = Arc::new(Notify::new());
        let counter = calls.clone();
        let mut feed = Feed::spawn(
            PathBuf::from("/unused-astra-nudge-test"),
            "test",
            Duration::from_secs(30),
            notify.clone(),
            |a: &usize, b: &usize| a == b,
            move |_| {
                let counter = counter.clone();
                Box::pin(async move { Ok(counter.fetch_add(1, Ordering::SeqCst) + 1) })
            },
        );
        tokio::time::timeout(Duration::from_secs(1), notify.notified())
            .await
            .unwrap();
        assert_eq!(feed.take(), Some(Ok(1)));

        let start = Instant::now();
        feed.nudge();
        tokio::time::timeout(Duration::from_secs(1), notify.notified())
            .await
            .unwrap();
        assert!(start.elapsed() < Duration::from_millis(200));
        assert_eq!(feed.take(), Some(Ok(2)));
    }

    #[tokio::test]
    async fn feed_reconnect_uses_50ms_initial_backoff() {
        let calls = Arc::new(AtomicUsize::new(0));
        let notify = Arc::new(Notify::new());
        let counter = calls.clone();
        let mut feed = Feed::spawn(
            PathBuf::from("/unused-astra-backoff-test"),
            "test",
            Duration::from_secs(30),
            notify.clone(),
            |a: &usize, b: &usize| a == b,
            move |_| {
                let counter = counter.clone();
                Box::pin(async move {
                    if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                        anyhow::bail!("disconnected")
                    }
                    Ok(1usize)
                })
            },
        );
        let start = Instant::now();
        tokio::time::timeout(Duration::from_millis(200), async {
            loop {
                if matches!(feed.take(), Some(Ok(1))) {
                    break;
                }
                notify.notified().await;
            }
        })
        .await
        .unwrap();
        assert!(start.elapsed() < Duration::from_millis(200));
    }

    #[test]
    fn runtime_view_eq_detects_telemetry_egress_changes() {
        let mut a = astra_model::runtime::RuntimeView {
            snapshot: Default::default(),
            telemetry: Some(astra_model::runtime::RuntimeTelemetry {
                egress: Some(Box::new(astra_model::runtime::EgressStatus {
                    mode: "auto".into(),
                    interface: Some("en0".into()),
                    gateway: Some("192.168.1.1".into()),
                    ..Default::default()
                })),
                ..Default::default()
            }),
        };
        let mut b = a.clone();
        assert!(runtime_view_eq(&a, &b));
        b.telemetry.as_mut().unwrap().egress.as_mut().unwrap().interface = Some("en1".into());
        assert!(!runtime_view_eq(&a, &b));
        a.telemetry.as_mut().unwrap().egress = None;
        assert!(!runtime_view_eq(&a, &b));
    }

    #[tokio::test]
    async fn manager_feed_error_does_not_strobe_core_runtime_error_when_active_core_running() {
        use astra_model::{
            control::TelemetryBaseline,
            runtime::{ProcessMetrics, RuntimeTelemetry, RuntimeView, Snapshot},
        };

        let (list_tx, list_rx) = watch::channel(None);
        let (rt_tx, rt_rx) = watch::channel(None);
        let notify = Arc::new(Notify::new());
        let list_feed = Feed {
            receiver: list_rx,
            nudge: Arc::new(Notify::new()),
            handle: tokio::spawn(std::future::pending()),
        };

        let mut feeds = Feeds {
            ready: false,
            layer: crate::client::data_layer::DataLayer::for_test(
                list_feed,
                rt_rx,
                ("proxy".into(), 42),
                notify.clone(),
            ),
        };

        let mut ui = crate::client::state::Client::new();
        let snapshot = RowsSnapshot {
            rows: vec![Row {
                instance: Instance {
                    name: "proxy".into(),
                    config: PathBuf::from("proxy.toml"),
                },
                pid: Some(42),
                state: "Running".into(),
                uptime: 5,
                changed: false,
            }],
            details: None,
        };
        ui.update_rows(snapshot.clone());
        ui.active_profile = Some("proxy".into());

        let frame = || TelemetryBaseline {
            sampled_at_ms: 1000,
            process: ProcessMetrics::default(),
            upload_bps: 10,
            download_bps: 20,
            applied: None,
            internal: None,
            view: RuntimeView {
                snapshot: Snapshot {
                    pid: 42,
                    ..Default::default()
                },
                telemetry: Some(RuntimeTelemetry {
                    host_boot_id: "boot-1".into(),
                    sample_sequence: 1,
                    sample_elapsed_ms: 1000,
                    coverage: astra_model::runtime::Coverage::Complete,
                    ..Default::default()
                }),
            },
        };

        let err_msg = "连接中断，自动重连：Broken pipe (os error 32)".to_owned();
        list_tx.send_replace(Some(Err(err_msg.clone())));
        rt_tx.send_replace(Some(Ok(frame())));

        tokio::task::LocalSet::new()
            .run_until(async move {
                feeds.poll(&mut ui).await;
                assert!(ui.runtime.error.is_empty());
                assert_eq!(ui.runtime.manager_error, err_msg);

                // Subsequent healthy telemetry frame must NOT clear `manager_error` (no 500ms strobing).
                rt_tx.send_replace(Some(Ok(frame())));
                feeds.poll(&mut ui).await;
                assert!(ui.runtime.error.is_empty());
                assert_eq!(ui.runtime.manager_error, err_msg);

                // A succeeding Instances snapshot clears `manager_error` cleanly.
                list_tx.send_replace(Some(Ok(snapshot)));
                feeds.poll(&mut ui).await;
                assert!(ui.runtime.manager_error.is_empty());
                assert!(ui.runtime.error.is_empty());
            })
            .await;
    }

    #[tokio::test]
    async fn events_feed_suppresses_first_transient_failure_and_surfaces_persistent_failure() {
        let fixture = crate::client::import::tests::Fixture::new();
        let socket = fixture.0.join("events-grace.sock");
        let listener = astra_platform::platform::LocalListener::bind(&socket).unwrap();

        let server = tokio::spawn(async move {
            let reply_instances = |stream: astra_platform::platform::LocalStream, id: String| async move {
                let mut stream = stream;
                let resp = v2::Response::success(
                    id,
                    v2::ResponseBody::Instances(vec![v2::Instance {
                        id: "1".into(),
                        name: "proxy".into(),
                        config: PathBuf::from("proxy.toml"),
                        pid: None,
                        state: "Stopped".into(),
                        uptime_secs: 0,
                        capabilities: vec![],
                        changed: false,
                        details: None,
                    }]),
                );
                astra_ipc::management::client::send(&mut stream, &resp)
                    .await
                    .unwrap();
            };

            // 1. Initial Instances succeeds (`ever_connected = true`).
            let (mut s, _) = listener.accept().await.unwrap();
            let req: v2::Request = astra_ipc::management::client::receive(&mut s).await.unwrap();
            reply_instances(s, req.id).await;

            // 2. First Events call drops immediately (1st transient failure -> suppressed).
            let (mut s, _) = listener.accept().await.unwrap();
            let _req: v2::Request = astra_ipc::management::client::receive(&mut s).await.unwrap();
            drop(s);

            // 3. Recovery Instances succeeds; resets `consecutive_failures = 0`.
            let (mut s, _) = listener.accept().await.unwrap();
            let req: v2::Request = astra_ipc::management::client::receive(&mut s).await.unwrap();
            reply_instances(s, req.id).await;

            // 4. Two consecutive failures -> 2nd emits `Err("连接中断，自动重连：...")`.
            for _ in 0..2 {
                let (mut s, _) = listener.accept().await.unwrap();
                let _req: v2::Request = astra_ipc::management::client::receive(&mut s).await.unwrap();
                drop(s);
            }
        });

        let notify = Arc::new(Notify::new());
        let mut feed = Feed::instances_with_events(socket, notify.clone(), None);

        // Initial snapshot arrives.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(res) = feed.take() {
                    assert!(res.is_ok());
                    break;
                }
                notify.notified().await;
            }
        })
        .await
        .unwrap();

        // Recovery snapshot arrives; first transient failure never surfaced an Err.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(res) = feed.take() {
                    assert!(res.is_ok(), "1st transient failure must be suppressed: {res:?}");
                    break;
                }
                notify.notified().await;
            }
        })
        .await
        .unwrap();

        // Persistent 2nd consecutive failure surfaces Err.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(res) = feed.take() {
                    let err = res.expect_err("2nd consecutive failure must emit Err");
                    assert!(err.contains("连接中断，自动重连："));
                    break;
                }
                notify.notified().await;
            }
        })
        .await
        .unwrap();

        server.await.unwrap();
    }
}
