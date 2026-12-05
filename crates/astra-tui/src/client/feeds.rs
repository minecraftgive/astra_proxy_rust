//! Bounded reconnecting v2 subscriptions with injected frontend wake-ups.
use crate::client::protocol::*;
use anyhow::Result;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, Weak},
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
}

impl<T: Clone + Send + Sync + 'static> Feed<T> {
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
        && option_eq(&a.network_recovery, &b.network_recovery, |x, y| {
            x.state == y.state
                && x.timestamp_ms == y.timestamp_ms
                && x.message == y.message
                && x.journal == y.journal
                && x.boot_id == y.boot_id
        })
        && option_eq(&a.server_status, &b.server_status, |x, y| {
            x.pid == y.pid
                && x.uptime_secs == y.uptime_secs
                && x.active == y.active
                && x.accepted == y.accepted
                && x.rejected == y.rejected
                && x.upload == y.upload
                && x.download == y.download
                && x.listeners == y.listeners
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

impl Feed<RowsSnapshot> {
    pub fn instances(socket: PathBuf, notify: Arc<Notify>) -> Self {
        Self::spawn(
            socket,
            "instance state",
            Duration::from_millis(500),
            notify,
            rows_snapshot_eq,
            |socket| {
                Box::pin(async move {
                    match query(socket, v2::Query::Instances).await? {
                        v2::ResponseBody::Instances(items) => Ok(rows_from_v2(items)),
                        other => anyhow::bail!("Expected instances, received {other:?}"),
                    }
                })
            },
        )
    }
}

impl Feed<astra_model::runtime::RuntimeView> {
    pub fn runtime(
        log_socket: PathBuf,
        control_socket: Option<PathBuf>,
        expected_pid: u32,
        expected_boot_id: Option<String>,
        interval_ms: u64,
        notify: Arc<Notify>,
    ) -> Self {
        Self::spawn(
            log_socket,
            "core runtime",
            Duration::from_millis(interval_ms.max(50)),
            notify,
            runtime_view_eq,
            move |_| {
                let control_socket = control_socket.clone();
                let expected_boot_id = expected_boot_id.clone();
                Box::pin(async move {
                    let socket = control_socket
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("Core control socket unavailable"))?;
                    crate::client::core_link::runtime_view(
                        socket,
                        Some(expected_pid),
                        expected_boot_id.as_deref(),
                    )
                    .await
                })
            },
        )
    }
}

use crate::client::{i18n::t, operations};
use std::time::Instant;

#[derive(Default)]
pub struct PollUpdate {
    pub changed: bool,
    pub host_restarted: bool,
    pub live_reset: bool,
    pub runtime_updated: bool,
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

pub struct Feeds {
    pub ready: bool,
    socket: PathBuf,
    list: Feed<RowsSnapshot>,
    runtime: Option<(RuntimeKey, Feed<astra_model::runtime::RuntimeView>)>,
    metadata: Option<(String, JoinHandle<operations::Metadata>)>,
    metadata_time: Instant,
    program_info: Option<JoinHandle<Result<v2::ProgramInfo, String>>>,
    local_info: Option<JoinHandle<Result<v2::ProgramInfo, String>>>,
    list_online: bool,
    notify: Arc<Notify>,
    targets: Arc<Mutex<NudgeTargets>>,
    local_build: astra_platform::program_info::BuildInfo,
}

impl Drop for Feeds {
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

impl Feeds {
    pub fn new(socket: &std::path::Path, notify: Arc<Notify>) -> Self {
        let list = Feed::instances(socket.into(), notify.clone());
        let targets = Arc::new(Mutex::new(NudgeTargets {
            list: Arc::downgrade(&list.nudge),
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
            socket: socket.into(),
            list,
            notify,
            targets,
            local_build: astra_platform::build_info!(),
            ready: false,
            runtime: None,
            metadata: None,
            metadata_time: Instant::now() - Duration::from_secs(3),
            program_info: None,
            local_info: None,
            list_online: false,
        }
    }

    pub fn nudge(&self) {
        self.list.nudge();
        if let Some((_, feed)) = &self.runtime {
            feed.nudge();
        }
    }

    pub fn with_local_build_info(mut self, build: astra_platform::program_info::BuildInfo) -> Self {
        self.local_build = build;
        self
    }

    pub async fn poll(&mut self, ui: &mut crate::client::state::Client) -> PollUpdate {
        let mut update = PollUpdate::default();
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
                    ui.update_rows(snapshot);
                    if was_offline && ui.active_core().and_then(|r| r.pid).is_none() {
                        ui.runtime.error.clear();
                    }
                }
                Err(error) => {
                    self.list_online = false;
                    // Cached platform information must not imply the manager
                    // is still reachable after its state subscription fails.
                    if ui.program_info.data.is_some() {
                        ui.program_info.error = Some(error.clone());
                    }
                    ui.runtime.error = error;
                }
            }
        }
        update.changed |= self.poll_program_info(ui).await;
        // Runtime data always follows the active profile, whatever Profiles shows.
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
            self.runtime = key.map(|key| {
                let (_, pid, ref control_socket, ref boot_id) = key;
                let feed = Feed::runtime(
                    self.socket.clone(),
                    control_socket.clone(),
                    pid,
                    boot_id.clone(),
                    crate::client::bootstrap::UI_REFRESH_INTERVAL.as_millis() as u64,
                    self.notify.clone(),
                );
                (key, feed)
            });
            self.targets.lock().unwrap().runtime = self
                .runtime
                .as_ref()
                .map(|(_, feed)| Arc::downgrade(&feed.nudge));
            // This is a profile/host PID transition, not a reconnect of the same Feed.
            // Clear identity before the old Snapshot is lost, including legacy peers.
            ui.reset_runtime_identity();
            update.live_reset = true;
        }
        if let Some(((name, pid, _, _), feed)) = &mut self.runtime {
            if let Some(result) = feed.take() {
                update.changed = true;
                match result {
                    Ok(view) if view.snapshot.pid == *pid => {
                        ui.accept_runtime_view(name.clone(), view);
                        update.runtime_updated = true;
                    }
                    Ok(_) => ui.runtime_disconnected(t("Runtime identity changed").into()),
                    Err(error) => ui.runtime_disconnected(error),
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

    async fn poll_program_info(&mut self, ui: &mut crate::client::state::Client) -> bool {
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
        if ui.page != crate::client::navigation::SETTINGS {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
}
