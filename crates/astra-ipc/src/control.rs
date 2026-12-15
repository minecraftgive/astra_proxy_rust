//! Separate, owner-only management socket. Routing IPC remains unchanged.
mod fake_ip;
mod server;
pub mod stream;
use astra_platform::platform::LocalListener as UnixListener;
pub use fake_ip::{
    fake_ip_lookup, fake_ip_lookup_verified, FakeIpLookupError, FakeIpLookupErrorKind,
};
use serde::Serialize;
use std::{io, path::PathBuf, time::Instant};
use tokio::time::{timeout, Duration};

use astra_model::control::*;
pub use astra_model::control::{ConfigFileSnapshot, ConfigSnapshot};
pub use crate::API_VERSION;
// Publish immutable complete snapshots. A panicking publisher cannot poison
// status/identity requests or expose a path paired with a different digest.
static APPLIED: std::sync::OnceLock<arc_swap::ArcSwapOption<Applied>> = std::sync::OnceLock::new();
fn applied_state() -> &'static arc_swap::ArcSwapOption<Applied> {
    APPLIED.get_or_init(arc_swap::ArcSwapOption::empty)
}
fn applied_snapshot() -> Option<Applied> {
    applied_state().load_full().as_deref().cloned()
}
pub fn config_digest(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}
pub fn combined_config_digest(core_text: &str, routing_text: Option<&str>) -> u64 {
    bundle_config_digest(core_text, &[], routing_text)
}
pub fn bundle_config_digest(
    core_text: &str,
    node_files: &[ConfigFileSnapshot],
    routing_text: Option<&str>,
) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hasher.write(core_text.as_bytes());
    hasher.write_u8(0xff);
    hasher.write(routing_text.unwrap_or("").as_bytes());
    if !node_files.is_empty() {
        hasher.write_u8(0xfe);
        for file in node_files {
            hasher.write(file.path.to_string_lossy().as_bytes());
            hasher.write_u8(0xfd);
            hasher.write(file.text.as_bytes());
            hasher.write_u8(0xfc);
        }
    }
    hasher.finish()
}
pub fn applied(path: &std::path::Path, text: &str) {
    applied_with_routing(path, text, None);
}
pub fn applied_with_routing(path: &std::path::Path, text: &str, routing_text: Option<&str>) {
    applied_bundle(path, text, &[], routing_text);
}
pub fn applied_bundle(
    path: &std::path::Path,
    text: &str,
    node_files: &[ConfigFileSnapshot],
    routing_text: Option<&str>,
) {
    publish_applied(applied_state(), path, text, node_files, routing_text);
}
fn publish_applied(
    state: &arc_swap::ArcSwapOption<Applied>,
    path: &std::path::Path,
    text: &str,
    node_files: &[ConfigFileSnapshot],
    routing_text: Option<&str>,
) {
    state.store(Some(std::sync::Arc::new(Applied {
        path: path.to_owned(),
        digest: bundle_config_digest(text, node_files, routing_text),
    })));
}

type FakeLookup = std::sync::Arc<
    dyn Fn(
            Vec<std::net::IpAddr>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Vec<FakeIpMapping>, String>> + Send>,
        > + Send
        + Sync,
>;
type InspectConnectionFn = std::sync::Arc<
    dyn Fn(
            u64,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<ConnectionInspection, String>> + Send>,
        > + Send
        + Sync,
>;
pub struct Control {
    candidate: astra_platform::lifecycle::Candidate,
    listener: Option<UnixListener>,
    started: Instant,
    fake_lookup: Option<FakeLookup>,
    telemetry: Option<stream::Provider>,
    inspect_connection: Option<InspectConnectionFn>,
}

impl Control {
    pub fn with_runtime_telemetry<F, Fut>(mut self, sample: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<String, String>> + Send + 'static,
    {
        self.telemetry = Some(std::sync::Arc::new(move |_| {
            let fut = sample();
            Box::pin(async move { fut.await.map(stream::Source::Legacy) })
        }));
        self
    }
    pub fn with_telemetry_view<F, Fut>(mut self, sample: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<astra_model::runtime::RuntimeView, String>>
            + Send
            + 'static,
    {
        self.telemetry = Some(std::sync::Arc::new(move |_| {
            let fut = sample();
            Box::pin(async move { fut.await.map(stream::Source::View) })
        }));
        self
    }
    pub fn with_topic_telemetry<F, Fut>(mut self, sample: F) -> Self
    where
        F: Fn(u8) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<astra_model::runtime::RuntimeView, String>>
            + Send
            + 'static,
    {
        self.telemetry = Some(std::sync::Arc::new(move |mask| {
            let fut = sample(mask);
            Box::pin(async move { fut.await.map(stream::Source::View) })
        }));
        self
    }
    pub fn with_inspect_connection<F, Fut>(mut self, inspect: F) -> Self
    where
        F: Fn(u64) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<ConnectionInspection, String>> + Send + 'static,
    {
        self.inspect_connection = Some(std::sync::Arc::new(move |id| Box::pin(inspect(id))));
        self
    }
    pub fn with_fake_ip_lookup<F, Fut>(mut self, lookup: F) -> Self
    where
        F: Fn(Vec<std::net::IpAddr>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Vec<FakeIpMapping>, String>> + Send + 'static,
    {
        self.fake_lookup = Some(std::sync::Arc::new(move |addresses| {
            Box::pin(lookup(addresses))
        }));
        self
    }
    /// Opt-in so existing standalone commands retain their behavior.
    pub fn from_env() -> io::Result<Self> {
        Self::bind(std::env::var_os("ASTRA_CONTROL_SOCKET").map(PathBuf::from))
    }

    pub fn bind(path: Option<PathBuf>) -> io::Result<Self> {
        let candidate = astra_platform::lifecycle::Candidate::from_env()?;
        let listener = match &path {
            Some(path) => {
                let listener = astra_platform::platform::bind_listener(path)?;
                astra_platform::platform::set_private(
                    astra_platform::platform::endpoint_path(path),
                    0o600,
                )?;
                Some(listener)
            }
            None => None,
        };
        Ok(Self {
            candidate,
            listener,
            started: Instant::now(),
            fake_lookup: None,
            telemetry: None,
            inspect_connection: None,
        })
    }

    pub async fn shutdown(&self) -> io::Result<()> {
        self.run(|_| async { Err("Reload is not supported".to_owned()) })
            .await
    }

    /// Reload is acknowledged only after the candidate has been committed.
    pub async fn run<F, Fut>(&self, reload: F) -> io::Result<()>
    where
        F: FnMut(Option<PathBuf>) -> Fut,
        Fut: std::future::Future<Output = Result<(), String>> + Send,
    {
        self.run_with_snapshot(reload, || async {
            Err("Configuration snapshots are not supported".to_owned())
        })
        .await
    }

    pub async fn run_with_snapshot<F, Fut, G, SnapshotFuture>(
        &self,
        reload: F,
        snapshot: G,
    ) -> io::Result<()>
    where
        F: FnMut(Option<PathBuf>) -> Fut,
        Fut: std::future::Future<Output = Result<(), String>> + Send,
        G: FnMut() -> SnapshotFuture,
        SnapshotFuture: std::future::Future<Output = Result<ConfigSnapshot, String>> + Send,
    {
        self.run_with_handlers(reload, snapshot, |_| async {
            Err("Route explanation is not supported by this core".to_owned())
        })
        .await
    }

    pub async fn run_with_handlers<F, Fut, G, SnapshotFuture, H, ExplainFuture>(
        &self,
        reload: F,
        snapshot: G,
        explain: H,
    ) -> io::Result<()>
    where
        F: FnMut(Option<PathBuf>) -> Fut,
        Fut: std::future::Future<Output = Result<(), String>> + Send,
        G: FnMut() -> SnapshotFuture,
        SnapshotFuture: std::future::Future<Output = Result<ConfigSnapshot, String>> + Send,
        H: FnMut(astra_model::RouteRequest) -> ExplainFuture,
        ExplainFuture: std::future::Future<Output = Result<RouteExplanation, String>> + Send,
    {
        self.run_with_updates(reload, snapshot, explain, || async {
            Err("Subscription updates are not supported by this core".into())
        })
        .await
    }
    pub async fn run_with_updates<F, Fut, G, SnapshotFuture, H, ExplainFuture, U, UpdateFuture>(
        &self,
        reload: F,
        snapshot: G,
        explain: H,
        update: U,
    ) -> io::Result<()>
    where
        F: FnMut(Option<PathBuf>) -> Fut,
        Fut: std::future::Future<Output = Result<(), String>> + Send,
        G: FnMut() -> SnapshotFuture,
        SnapshotFuture: std::future::Future<Output = Result<ConfigSnapshot, String>> + Send,
        H: FnMut(astra_model::RouteRequest) -> ExplainFuture,
        ExplainFuture: std::future::Future<Output = Result<RouteExplanation, String>> + Send,
        U: FnMut() -> UpdateFuture,
        UpdateFuture: std::future::Future<Output = Result<(), String>> + Send,
    {
        self.run_with_runtime(reload, snapshot, explain, update, |_| async {
            Err("Runtime controls are not supported by this core".into())
        })
        .await
    }
    pub async fn run_with_runtime<
        F,
        Fut,
        G,
        SnapshotFuture,
        H,
        ExplainFuture,
        U,
        UpdateFuture,
        R,
        RuntimeFuture,
    >(
        &self,
        reload: F,
        snapshot: G,
        explain: H,
        update: U,
        runtime: R,
    ) -> io::Result<()>
    where
        F: FnMut(Option<PathBuf>) -> Fut,
        Fut: std::future::Future<Output = Result<(), String>> + Send,
        G: FnMut() -> SnapshotFuture,
        SnapshotFuture: std::future::Future<Output = Result<ConfigSnapshot, String>> + Send,
        H: FnMut(astra_model::RouteRequest) -> ExplainFuture,
        ExplainFuture: std::future::Future<Output = Result<RouteExplanation, String>> + Send,
        U: FnMut() -> UpdateFuture,
        UpdateFuture: std::future::Future<Output = Result<(), String>> + Send,
        R: FnMut(astra_model::runtime::Command) -> RuntimeFuture,
        RuntimeFuture:
            std::future::Future<Output = Result<astra_model::runtime::Snapshot, String>> + Send,
    {
        server::run(self, reload, snapshot, explain, update, runtime).await
    }
}

type ControlPeer = crate::session::Peer<Request, Response>;
type ControlPeerKey = (PathBuf, u8, Option<(u32, String)>);
type ControlPeers = std::collections::HashMap<ControlPeerKey, ControlPeer>;
static POOL: std::sync::OnceLock<std::sync::Mutex<ControlPeers>> = std::sync::OnceLock::new();
fn peer_pool(pool: &std::sync::Mutex<ControlPeers>) -> std::sync::MutexGuard<'_, ControlPeers> {
    match pool.lock() {
        Ok(peers) => peers,
        Err(poisoned) => {
            // This is only a connection cache. Existing calls hold their own
            // peer; clearing the cache neither cancels nor replays a mutation.
            let mut peers = poisoned.into_inner();
            peers.clear();
            pool.clear_poison();
            tracing::error!("Control connection cache was poisoned; discarded cached peers without replaying calls");
            peers
        }
    }
}
async fn rpc(path: &std::path::Path, command: Command, seconds: u64) -> io::Result<Response> {
    rpc_inner(path, None, command, seconds).await
}
async fn rpc_verified(
    path: &std::path::Path,
    expected_pid: u32,
    expected_boot_id: &str,
    command: Command,
    seconds: u64,
) -> io::Result<Response> {
    rpc_inner(path, Some((expected_pid, expected_boot_id)), command, seconds).await
}
async fn rpc_inner(
    path: &std::path::Path,
    expected: Option<(u32, &str)>,
    command: Command,
    seconds: u64,
) -> io::Result<Response> {
    let lane = match &command {
        Command::FakeIpLookup { .. }
        | Command::RuntimeTelemetry { .. }
        | Command::WatchTelemetry { .. }
        | Command::InspectConnection { .. }
        | Command::Monitor
        | Command::Status
        | Command::Runtime(astra_model::runtime::Command::Snapshot) => 0,
        Command::GetConfig | Command::ExplainRoute(_) => 2,
        _ => 1,
    };
    let key_identity = expected.map(|(pid, boot_id)| (pid, boot_id.to_owned()));
    let peer = {
        let mut pool = peer_pool(POOL.get_or_init(Default::default));
        pool.retain(|_, peer| !peer.is_closed());
        if pool.len() >= 128 {
            if let Some(key) = pool.keys().next().cloned() {
                pool.remove(&key);
            }
        }
        pool.entry((path.to_owned(), lane, key_identity.clone()))
            .or_insert_with(|| match key_identity {
                Some((pid, boot_id)) => ControlPeer::new_verified(path.to_owned(), pid, move || Request {
                    api_version: crate::API_VERSION,
                    expected_boot_id: Some(boot_id.clone()),
                    command: Command::Session,
                }),
                None => ControlPeer::new(path.to_owned(), || Request {
                    api_version: crate::API_VERSION,
                    expected_boot_id: None,
                    command: Command::Session,
                }),
            })
            .clone()
    };
    let stopping = matches!(&command, Command::Stop | Command::StopIdentified { .. });
    let result = peer
        .request(
            Request {
                api_version: crate::API_VERSION,
                expected_boot_id: expected.map(|(_, boot_id)| boot_id.to_owned()),
                command,
            },
            Duration::from_secs(seconds),
        )
        .await;
    if stopping && result.is_ok() {
        peer_pool(POOL.get_or_init(Default::default)).retain(|(endpoint, _, _), _| endpoint != path);
    }
    result
}
const MANAGEMENT_RELOAD_TIMEOUT_SECS: u64 = 65;
const MANAGEMENT_UPDATE_TIMEOUT_SECS: u64 = 65;
const MANAGEMENT_DEFAULT_TIMEOUT_SECS: u64 = 3;

pub async fn identity(path: &std::path::Path) -> io::Result<Identity> {
    timeout(Duration::from_secs(3), async {
        let mut stream = astra_platform::platform::connect_trusted(path).await?;
        let peer = astra_platform::platform::peer_process_id(&stream)?;
        crate::send(
            &mut stream,
            &Request {
                api_version: crate::API_VERSION,
                expected_boot_id: None,
                command: Command::Identity,
            },
        )
        .await?;
        let identity: Identity = crate::receive_bounded(&mut stream, 16 * 1024).await?;
        if identity.version != 1 || identity.process.pid != peer {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "lifecycle identity does not match IPC peer",
            ));
        }
        Ok(identity)
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "core identity timed out"))?
}

fn validate_control_command(command: &Command) -> io::Result<()> {
    if matches!(
        command,
        Command::FakeIpLookup { .. }
            | Command::RuntimeTelemetry { .. }
            | Command::Identity
            | Command::GetConfig
            | Command::ExplainRoute(_)
            | Command::Runtime(_)
            | Command::Session
            | Command::WatchRuntime { .. }
            | Command::WatchTelemetry { .. }
            | Command::WatchTelemetryStream { .. }
            | Command::Capabilities
            | Command::InspectConnection { .. }
    ) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Use the matching management helper for this command",
        ));
    }
    Ok(())
}

fn status_timeout_secs(command: &Command) -> u64 {
    match command {
        Command::Reload { .. } => MANAGEMENT_RELOAD_TIMEOUT_SECS,
        Command::UpdateSubscriptions => MANAGEMENT_UPDATE_TIMEOUT_SECS,
        _ => MANAGEMENT_DEFAULT_TIMEOUT_SECS,
    }
}

fn decode_status_response(response: Response) -> io::Result<Status> {
    match response {
        Response::Status(status) => {
            if status.api_version != crate::API_VERSION {
                return Err(io::Error::other("unsupported management version"));
            }
            if let Some(error) = &status.error {
                return Err(io::Error::other(error.clone()));
            }
            Ok(status)
        }
        _ => Err(io::Error::other("unexpected core response")),
    }
}

pub async fn request(path: &std::path::Path, command: Command) -> io::Result<Status> {
    validate_control_command(&command)?;
    let seconds = status_timeout_secs(&command);
    decode_status_response(rpc(path, command, seconds).await?)
}

pub async fn request_verified(
    path: &std::path::Path,
    expected_pid: u32,
    expected_boot_id: &str,
    command: Command,
) -> io::Result<Status> {
    validate_control_command(&command)?;
    let seconds = status_timeout_secs(&command);
    decode_status_response(rpc_verified(path, expected_pid, expected_boot_id, command, seconds).await?)
}

pub async fn runtime_telemetry(path: &std::path::Path) -> io::Result<serde_json::Value> {
    let identity = identity(path).await?;
    let response = rpc_verified(
        path,
        identity.process.pid,
        &identity.boot_id,
        Command::RuntimeTelemetry {
            expected_boot_id: identity.boot_id.clone(),
        },
        3,
    )
    .await?;
    let Response::RuntimeTelemetry(result) = response else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unexpected runtime telemetry response",
        ));
    };
    let value: serde_json::Value = serde_json::from_str(&result.map_err(io::Error::other)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if value["pid"].as_u64() != Some(u64::from(identity.process.pid))
        || value["telemetry"]["host_boot_id"].as_str() != Some(&identity.boot_id)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Runtime telemetry identity changed",
        ));
    }
    Ok(value)
}
pub async fn runtime_telemetry_verified(
    path: &std::path::Path,
    expected_pid: u32,
    expected_boot_id: &str,
) -> io::Result<astra_model::runtime::RuntimeView> {
    let response = rpc_verified(
        path,
        expected_pid,
        expected_boot_id,
        Command::RuntimeTelemetry {
            expected_boot_id: expected_boot_id.to_owned(),
        },
        3,
    )
    .await?;
    let Response::RuntimeTelemetry(result) = response else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unexpected runtime telemetry response",
        ));
    };
    let view: astra_model::runtime::RuntimeView =
        serde_json::from_str(&result.map_err(io::Error::other)?)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if view.snapshot.pid != expected_pid
        || view
            .telemetry
            .as_ref()
            .map(|t| t.host_boot_id.as_str())
            != Some(expected_boot_id)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Runtime telemetry identity changed",
        ));
    }
    Ok(view)
}
/// Read process-local instrumentation without changing core state.
pub async fn monitor(path: &std::path::Path) -> io::Result<astra_model::monitor::InternalSnapshot> {
    match rpc(path, Command::Monitor, 4).await? {
        Response::Monitor(result) => result.map_err(io::Error::other),
        _ => Err(io::Error::other(
            "internal monitoring is unavailable; update the core",
        )),
    }
}
pub async fn monitor_verified(
    path: &std::path::Path,
    expected_pid: u32,
    expected_boot_id: &str,
) -> io::Result<astra_model::monitor::InternalSnapshot> {
    match rpc_verified(path, expected_pid, expected_boot_id, Command::Monitor, 4).await? {
        Response::Monitor(result) => result.map_err(io::Error::other),
        _ => Err(io::Error::other(
            "internal monitoring is unavailable; update the core",
        )),
    }
}
pub async fn config_snapshot(path: &std::path::Path) -> io::Result<ConfigSnapshot> {
    match rpc(path, Command::GetConfig, 4).await? {
        Response::Config(reply) => reply.map_err(io::Error::other),
        _ => Err(io::Error::other("unexpected snapshot response")),
    }
}
pub async fn explain_route(
    path: &std::path::Path,
    request: astra_model::RouteRequest,
) -> io::Result<RouteExplanation> {
    match rpc(path, Command::ExplainRoute(request), 4).await? {
        Response::Explanation(reply) => reply.map_err(io::Error::other),
        _ => Err(io::Error::other("unexpected explanation response")),
    }
}
pub async fn explain_route_verified(
    path: &std::path::Path,
    expected_pid: u32,
    expected_boot_id: &str,
    request: astra_model::RouteRequest,
) -> io::Result<RouteExplanation> {
    match rpc_verified(
        path,
        expected_pid,
        expected_boot_id,
        Command::ExplainRoute(request),
        4,
    )
    .await?
    {
        Response::Explanation(reply) => {
            let explanation = reply.map_err(io::Error::other)?;
            if explanation.pid != expected_pid {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Core PID changed during explain_route",
                ));
            }
            Ok(explanation)
        }
        _ => Err(io::Error::other("unexpected explanation response")),
    }
}
pub async fn runtime(
    path: &std::path::Path,
    command: astra_model::runtime::Command,
) -> io::Result<astra_model::runtime::Snapshot> {
    let seconds = if matches!(command, astra_model::runtime::Command::Snapshot) {
        4
    } else {
        65
    };
    match rpc(path, Command::Runtime(command), seconds).await? {
        Response::Runtime(reply) => reply.map_err(io::Error::other),
        _ => Err(io::Error::other("unexpected runtime response")),
    }
}
pub async fn runtime_verified(
    path: &std::path::Path,
    expected_pid: u32,
    expected_boot_id: &str,
    command: astra_model::runtime::Command,
) -> io::Result<astra_model::runtime::Snapshot> {
    let seconds = if matches!(command, astra_model::runtime::Command::Snapshot) {
        4
    } else {
        65
    };
    match rpc_verified(
        path,
        expected_pid,
        expected_boot_id,
        Command::Runtime(command),
        seconds,
    )
    .await?
    {
        Response::Runtime(reply) => {
            let snapshot = reply.map_err(io::Error::other)?;
            if snapshot.pid != expected_pid {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Core PID changed during runtime command",
                ));
            }
            Ok(snapshot)
        }
        _ => Err(io::Error::other("unexpected runtime response")),
    }
}
pub async fn inspect_connection(
    path: &std::path::Path,
    expected_pid: u32,
    expected_boot_id: &str,
    connection_id: u64,
) -> io::Result<ConnectionInspection> {
    match rpc_verified(
        path,
        expected_pid,
        expected_boot_id,
        Command::InspectConnection { connection_id },
        4,
    )
    .await?
    {
        Response::ConnectionInspection(reply) => {
            let inspection = reply.map_err(io::Error::other)?;
            if inspection.pid != expected_pid || inspection.boot_id != expected_boot_id {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Core identity changed during connection inspection",
                ));
            }
            Ok(inspection)
        }
        _ => Err(io::Error::other("unexpected connection inspection response")),
    }
}
pub async fn watch_runtime(
    path: &std::path::Path,
    interval_ms: u64,
) -> io::Result<astra_platform::platform::LocalStream> {
    let mut stream = timeout(
        Duration::from_secs(3),
        astra_platform::platform::connect_trusted(path),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "watch connection timeout"))??;
    crate::send(
        &mut stream,
        &Request {
            api_version: crate::API_VERSION,
            expected_boot_id: None,
            command: Command::WatchRuntime { interval_ms },
        },
    )
    .await?;
    Ok(stream)
}
pub async fn watch_telemetry(
    path: &std::path::Path,
    expected_pid: u32,
    expected_boot_id: &str,
    interval_ms: u64,
) -> io::Result<astra_platform::platform::LocalStream> {
    let mut stream = timeout(
        Duration::from_secs(3),
        astra_platform::platform::connect_trusted(path),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "watch telemetry timeout"))??;
    let peer_pid = astra_platform::platform::peer_process_id(&stream)?;
    if peer_pid != expected_pid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("IPC peer PID mismatch: expected {expected_pid}, got {peer_pid}"),
        ));
    }
    crate::send(
        &mut stream,
        &Request {
            api_version: crate::API_VERSION,
            expected_boot_id: Some(expected_boot_id.to_owned()),
            command: Command::WatchTelemetry { interval_ms },
        },
    )
    .await?;
    Ok(stream)
}

#[cfg(test)]
#[path = "test/control_test.rs"]
mod tests;
