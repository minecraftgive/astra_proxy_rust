#[cfg(any(target_os = "linux", target_os = "macos"))]
mod elevation;
mod nettool_environment;
mod network;

async fn read_bounded(reader: impl tokio::io::AsyncRead + Unpin, limit: usize) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    reader
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .await?;
    anyhow::ensure!(
        bytes.len() <= limit,
        "Diagnostic process output exceeded limit"
    );
    Ok(bytes)
}

async fn write_stdin(stdin: Option<tokio::process::ChildStdin>, payload: Vec<u8>) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    if let Some(mut stdin) = stdin {
        if let Err(error) = stdin.write_all(&payload).await {
            if error.kind() != std::io::ErrorKind::BrokenPipe {
                return Err(error.into());
            }
        }
        let _ = stdin.shutdown().await;
    }
    Ok(())
}

async fn collect(
    child: &mut tokio::process::Child,
    payload: Vec<u8>,
) -> Result<std::process::Output> {
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().context("Missing diagnostic stdout")?;
    let stderr = child.stderr.take();
    let io_result = async {
        tokio::try_join!(
            write_stdin(stdin, payload),
            read_bounded(stdout, 1024 * 1024),
            async {
                match stderr {
                    Some(stderr) => read_bounded(stderr, 64 * 1024).await,
                    None => Ok(Vec::new()),
                }
            },
        )
    }
    .await;
    let (_, stdout, stderr) = match io_result {
        Ok(parts) => parts,
        Err(error) => {
            let _ = network::terminate(child).await;
            return Err(error);
        }
    };
    let status = child.wait().await?;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

async fn pipe_events<E: serde::de::DeserializeOwned>(
    (executable, runtime_dir): (PathBuf, PathBuf),
    flag: &str,
    config_path: PathBuf,
    payload: Vec<u8>,
    output: tokio::sync::mpsc::Sender<E>,
    incompatible: &str,
    mut inspect: impl FnMut(&mut E) -> bool,
) -> Result<()> {
    use tokio::io::AsyncBufReadExt;
    let mut child = core_process(executable, &runtime_dir)
        .arg(flag)
        .arg(config_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().context("Missing diagnostic stdout")?;
    let stderr = child.stderr.take().context("Missing diagnostic stderr")?;
    let write_task = tokio::spawn(write_stdin(stdin, payload));
    let stderr_task = tokio::spawn(read_bounded(stderr, 16 * 1024));
    let mut lines = tokio::io::BufReader::new(stdout).lines();
    let mut done = false;
    let stream_result: Result<()> = async {
        while let Some(line) = lines.next_line().await? {
            if line.trim().is_empty() {
                continue;
            }
            let mut event: E = serde_json::from_str(&line).context(incompatible.to_owned())?;
            done = inspect(&mut event);
            if output.send(event).await.is_err() {
                anyhow::bail!("Diagnostic receiver closed");
            }
            if done {
                break;
            }
        }
        Ok(())
    }
    .await;
    if let Err(error) = stream_result {
        let _ = network::terminate(&mut child).await;
        let _ = write_task.await;
        let _ = stderr_task.await;
        return Err(error);
    }
    let _ = write_task.await;
    let status = child.wait().await?;
    let stderr_bytes = stderr_task
        .await
        .unwrap_or_else(|_| Ok(Vec::new()))
        .unwrap_or_default();
    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr_bytes);
        let detail = detail.trim();
        if detail.is_empty() {
            anyhow::bail!("{incompatible}: diagnostic process exited with {status}");
        }
        anyhow::bail!("{incompatible}: {detail}");
    }
    anyhow::ensure!(done, "{incompatible}");
    Ok(())
}
mod probes;
mod recovery;
mod server;
mod updates;
use anyhow::{bail, Context, Result};
use astra_ipc::control;
use astra_ipc::management::v2::{InstanceDetails, LogLevel, MonitorSnapshot, SaveOutcome};
use astra_model::{control::Command, CoreKind};
use astra_platform::platform::set_private;
use astra_platform::platform::DirBuilderExt;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use astra_platform::platform::LocalListener as UnixListener;
#[cfg(all(test, windows))]
use astra_platform::platform::LocalListener as UnixListener;
use astra_platform::platform::OpenOptionsExt;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    process::{Child, Command as Process},
    time::{sleep, timeout},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SupervisedInstance {
    pub name: String,
    pub kind: CoreKind,
    pub config: PathBuf,
}

#[derive(Debug, Clone)]
pub(crate) struct SupervisedRow {
    pub instance: SupervisedInstance,
    pub pid: Option<u32>,
    pub state: String,
    pub uptime: u64,
    pub changed: bool,
    pub details: InstanceDetails,
}

#[derive(Debug, Clone)]
pub(crate) enum SupervisorCommand {
    Create {
        name: String,
        kind: CoreKind,
    },
    Add(SupervisedInstance),
    Remove(String),
    Start(String),
    StartSilent(String),
    ForceStart(String),
    Stop(String),
    Restart(String),
    Reload(String),
    Validate(String),
    PrepareConfig(String),
    SetConfig {
        name: String,
        path: PathBuf,
    },
    CloneConfig {
        name: String,
        destination: PathBuf,
    },
    SetLogLevel {
        name: String,
        level: LogLevel,
    },
    UpdateSubscriptions(String),
    ExplainRoute {
        name: String,
        request: astra_model::RouteRequest,
    },
    Runtime {
        name: String,
        command: astra_model::runtime::Command,
        expected_pid: Option<u32>,
    },
    PrepareElevation {
        name: String,
        expected_pid: Option<u32>,
    },
    CancelElevation {
        name: String,
        ticket: String,
    },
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
    MaintenanceRestore(Vec<String>),
    UpdateTransaction(astra_ipc::management::updates::UpdateRequest),
    Shutdown,
}

impl SupervisorCommand {
    pub(crate) fn description(&self) -> String {
        match self {
            Self::Create { name, .. } => format!("Create {name}"),
            Self::Add(i) => format!("Add {}", i.name),
            Self::Remove(name) => format!("Remove {name}"),
            Self::Start(name) => format!("Start {name}"),
            Self::StartSilent(name) => format!("Start {name}"),
            Self::ForceStart(name) => format!("Force start {name}"),
            Self::Stop(name) => format!("Stop {name}"),
            Self::Restart(name) => format!("Restart {name}"),
            Self::Reload(name) => format!("Reload {name}"),
            Self::Validate(name) => format!("Validate {name}"),
            Self::PrepareConfig(name) => format!("Prepare {name}"),
            Self::SetConfig { name, .. } => format!("Set config for {name}"),
            Self::CloneConfig { name, .. } => format!("Clone config for {name}"),
            Self::SetLogLevel { name, level } => {
                format!("Set log level for {name} to {}", level.as_str())
            }
            Self::UpdateSubscriptions(name) => format!("Update subscriptions for {name}"),
            Self::ExplainRoute { name, .. } => format!("Explain route for {name}"),
            Self::Runtime { name, .. } => format!("Update runtime for {name}"),
            Self::PrepareElevation { name, .. } => format!("Prepare elevation for {name}"),
            Self::CancelElevation { name, .. } => format!("Cancel elevation for {name}"),
            Self::Save { name, .. } => format!("Save configuration for {name}"),
            Self::SaveRouting { name, .. } => format!("Save routing configuration for {name}"),
            Self::MaintenanceRestore(_) => "Restore maintenance instances".into(),
            Self::UpdateTransaction(_) => "Update transaction".into(),
            Self::Shutdown => "Shutdown manager".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum SupervisorResult {
    Done(String),
    Runtime(astra_model::runtime::Snapshot),
    RouteExplanation(astra_model::control::RouteExplanation),
    Save(SaveOutcome),
    UpdateStatus(Box<astra_ipc::management::updates::UpdateStatus>),
    ElevationOffer(serde_json::Value),
}

#[cfg(windows)]
fn report_windows_elevation_warning(
    log: &Path,
    name: &str,
    progress: Option<&astra_ipc::progress::Sender>,
    warning: &str,
) {
    astra_platform::program_trust::append_warning(log, warning);
    if let Some(progress) = progress {
        progress.send_replace(Some(astra_ipc::progress::Progress::new(
            "Waiting for administrator approval",
            format!("{name} · WARN {warning} · approve the Windows UAC prompt for network routing"),
        )));
    }
}

#[derive(Clone, Default)]
struct Registry {
    instances: Vec<SupervisedInstance>,
}
#[derive(Default)]
struct RuntimeState {
    log_levels: HashMap<String, LogLevel>,
}
pub(super) struct Running {
    child: ManagedChild,
    config: String,
    routing_config: Option<String>,
    config_path: PathBuf,
}
struct OwnedChild {
    child: Child,
    committed: bool,
}
impl OwnedChild {
    fn new(child: Child) -> Self {
        Self {
            child,
            committed: false,
        }
    }
}
impl std::ops::Deref for OwnedChild {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.child
    }
}
impl std::ops::DerefMut for OwnedChild {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.child
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.child.start_kill();
        }
    }
}
enum ManagedChild {
    Reattached(recovery::Reattached),
    Normal(Box<OwnedChild>),
    #[cfg(windows)]
    Elevated(astra_platform::elevation::ElevatedChild),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Adopted(elevation::AdoptedChild),
}
impl ManagedChild {
    fn stop_command(&self) -> Command {
        match self {
            Self::Reattached(child) => Command::StopIdentified {
                boot_id: child.identity.boot_id.clone(),
                force: false,
            },
            _ => Command::Stop,
        }
    }
    fn id(&self) -> Option<u32> {
        match self {
            Self::Reattached(child) => Some(child.identity.process.pid),
            Self::Normal(child) => child.id(),
            #[cfg(windows)]
            Self::Elevated(child) => child.id(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::Adopted(child) => child.id(),
        }
    }
    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        match self {
            Self::Reattached(child) => child.try_wait(),
            Self::Normal(child) => child.try_wait(),
            #[cfg(windows)]
            Self::Elevated(child) => child.try_wait(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::Adopted(child) => child.try_wait(),
        }
    }
    async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        match self {
            Self::Reattached(child) => child.wait().await,
            Self::Normal(child) => child.wait().await,
            #[cfg(windows)]
            Self::Elevated(child) => child.wait().await,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::Adopted(child) => child.wait().await,
        }
    }
    async fn kill(&mut self) -> std::io::Result<()> {
        match self {
            Self::Reattached(child) => child.kill().await,
            Self::Normal(child) => child.kill().await,
            #[cfg(windows)]
            Self::Elevated(child) => child.kill().await,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::Adopted(child) => child.kill().await,
        }
    }
}
pub struct Manager {
    updates: updates::Updates,
    publisher: Option<std::sync::Arc<server::Hub>>,
    store: crate::database::Database,
    home: PathBuf,
    config_home: PathBuf,
    runtime_dir: PathBuf,
    runtime: RuntimeState,
    bin: PathBuf,
    registry: Registry,
    running: HashMap<String, Running>,
    blocked: HashMap<String, String>,
    exits: HashMap<String, String>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    elevations: HashMap<String, elevation::Pending>,
    elevation_events: Option<tokio::sync::mpsc::UnboundedSender<ElevationEvent>>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) type ElevationEvent = elevation::Event;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) type ElevationEvent = std::convert::Infallible;

pub(crate) async fn apply_elevation(manager: &mut Manager, event: ElevationEvent) {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    elevation::handle(manager, event).await;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = (manager, event);
}
const CONFIG_LIMIT: usize = 480 * 1024;

pub(crate) fn validate_name(name: &str) -> Result<()> {
    anyhow::ensure!(
        !name.is_empty()
            && name.len() <= 24
            && !name.eq_ignore_ascii_case("manager")
            && !name.eq_ignore_ascii_case("management")
            && !name.to_ascii_lowercase().starts_with("server-")
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'),
        crate::error::message(astra_ipc::management::v2::ErrorCode::InvalidRequest, "instance name must contain 1..24 ASCII letters, digits, dash or underscore; manager, management and server-* are reserved")
    );
    Ok(())
}

#[cfg(test)]
#[path = "test/manager_runtime_directory_test.rs"]
mod runtime_directory_tests;

/// The last bytes of a core log, for startup errors shown in the UI.
fn log_tail(path: &Path, limit: u64) -> String {
    let read = || -> std::io::Result<String> {
        let mut file = fs::File::open(path)?;
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(limit)))?;
        let mut bytes = Vec::new();
        file.take(limit).read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
    };
    read().unwrap_or_else(|_| format!("see {}", path.display()))
}

async fn prepare_control_endpoint(socket: &Path) -> Result<()> {
    if socket.exists() {
        match astra_platform::platform::recover_stale_endpoint(socket) {
            Ok(true) => eprintln!("Recovered stale control endpoint: {}", socket.display()),
            Ok(false) => {}
            Err(error) => {
                if let Ok(status) = control::request(socket, Command::Status).await {
                    bail!("Control endpoint {} belongs to running core PID {}; it is not owned by this manager", socket.display(), status.pid);
                }
                return Err(error).with_context(|| format!(
                    "Control endpoint could not be safely recovered: {}; it may be active or inaccessible; the marker was retained. Use Force start to replace the previous session", socket.display()));
            }
        }
    }
    anyhow::ensure!(
        !socket.exists(),
        "Control socket exists: {}; check for an orphaned core before removing it",
        socket.display()
    );
    Ok(())
}

struct DiagnosticPlan {
    runtime_dir: PathBuf,
    log_path: PathBuf,
    executable: PathBuf,
    config_path: PathBuf,
    text: String,
    running: bool,
    control: Option<(PathBuf, Option<u32>)>,
}
impl DiagnosticPlan {
    async fn refresh(&mut self) -> Result<()> {
        if let Some((socket, pid)) = &self.control {
            let snapshot = control::config_snapshot(socket)
                .await
                .context("Read active configuration")?;
            anyhow::ensure!(
                Some(snapshot.pid) == *pid,
                "Core PID changed; retry diagnostics"
            );
            anyhow::ensure!(
                snapshot.text.len() <= CONFIG_LIMIT,
                "Configuration exceeds 480 KiB"
            );
            self.config_path = snapshot.path;
            self.text = snapshot.text;
        }
        Ok(())
    }
    async fn stream(
        mut self,
        targets: Vec<String>,
        output: tokio::sync::mpsc::Sender<astra_model::diagnostics::Event>,
    ) -> Result<()> {
        use astra_model::diagnostics::Event;
        self.refresh().await?;
        let payload = serde_json::to_vec(&astra_model::diagnostics::Request {
            config: self.text,
            targets: Some(targets),
            list_targets: false,
        })?;
        let running = self.running;
        pipe_events(
            (self.executable, self.runtime_dir),
            "--diagnose-stream",
            self.config_path,
            payload,
            output,
            "Update proxy core to use live node tests",
            |event: &mut Event| {
                if let Event::Started { running_config, .. } = event {
                    *running_config = running;
                }
                matches!(event, Event::Done)
            },
        )
        .await
    }
    async fn run_diagnostics(
        self,
        targets: Option<Vec<String>>,
    ) -> Result<astra_model::diagnostics::Report> {
        let running = self.running;
        let output = self.run_job(targets, false, false).await?;
        let mut report: astra_model::diagnostics::Report =
            serde_json::from_slice(&output).context("Update the proxy core to use diagnostics")?;
        report.running_config = running;
        Ok(report)
    }
    async fn run_targets(self) -> Result<Vec<String>> {
        let output = self.run_job(None, true, false).await?;
        Ok(serde_json::from_slice(&output)?)
    }
    async fn run_refresh(self) -> Result<String> {
        let output = self.run_job(None, false, true).await?;
        Ok(String::from_utf8(output)?)
    }
    async fn run_job(
        mut self,
        targets: Option<Vec<String>>,
        list: bool,
        refresh: bool,
    ) -> Result<Vec<u8>> {
        {
            if let Some((socket, pid)) = &self.control {
                let snapshot = timeout(Duration::from_secs(5), control::config_snapshot(socket)).await.context("Active configuration timed out")?
                    .context("Read active configuration; update/restart the proxy core if snapshots are unavailable")?;
                anyhow::ensure!(
                    Some(snapshot.pid) == *pid,
                    "Core PID changed; retry diagnostics"
                );
                anyhow::ensure!(
                    snapshot.text.len() <= CONFIG_LIMIT,
                    "Configuration exceeds 480 KiB"
                );
                self.config_path = snapshot.path;
                self.text = snapshot.text;
            }
            let selected = targets.is_some() || list;
            let payload = if selected {
                serde_json::to_vec(&astra_model::diagnostics::Request {
                    config: self.text,
                    targets,
                    list_targets: list,
                })?
            } else {
                self.text.into_bytes()
            };
            // A stopped core has no inherited instance log. Redirect stderr
            // directly so progress remains visible even if the job times out.
            let refresh_log = if refresh {
                match OpenOptions::new()
                    .create(true)
                    .append(true)
                    .mode(0o600)
                    .open(&self.log_path)
                {
                    Ok(log) => Some(log),
                    Err(error) => {
                        eprintln!("Subscription refresh log could not be opened: {error}");
                        None
                    }
                }
            } else {
                None
            };
            let redirected = refresh_log.is_some();
            let mut child = core_process(self.executable, &self.runtime_dir)
                .arg(if refresh {
                    "--refresh-subscriptions-stdin"
                } else if selected {
                    "--diagnose-request"
                } else {
                    "--diagnose-stdin"
                })
                .arg(self.config_path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(refresh_log.map(Stdio::from).unwrap_or_else(Stdio::piped))
                .kill_on_drop(true)
                .spawn()?;
            let output = collect(&mut child, payload).await?;
            anyhow::ensure!(
                output.status.success(),
                "Diagnostic core failed: {}",
                if redirected {
                    log_tail(&self.log_path, 4096)
                } else {
                    String::from_utf8_lossy(
                        &output.stderr[output.stderr.len().saturating_sub(4096)..],
                    )
                    .into_owned()
                }
            );
            anyhow::ensure!(
                output.stdout.len() < 900 * 1024,
                "Diagnostic report exceeds limit"
            );
            Ok(output.stdout)
        }
    }
}

fn core_process(path: PathBuf, runtime_dir: &Path) -> Process {
    let mut command = astra_platform::platform::background_core(path);
    command.env("ASTRA_RUNTIME_DIR", runtime_dir);
    command
}

pub use astra_platform::storage::{atomic_write_default as atomic_write, private_dir};

fn read_config(path: &Path) -> Result<String> {
    let mut text = String::new();
    fs::File::open(path)?
        .take(CONFIG_LIMIT as u64 + 1)
        .read_to_string(&mut text)?;
    anyhow::ensure!(text.len() <= CONFIG_LIMIT, "Configuration exceeds 480 KiB");
    Ok(text)
}

fn config_auto_start(config: &toml::Value) -> bool {
    config
        .get("auto_start")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false)
}

pub(crate) fn read_config_auto_start(path: &Path) -> Result<bool> {
    let config: toml::Value = toml::from_str(&read_config(path)?)?;
    Ok(config_auto_start(&config))
}

/// Only NotFound creates a template; permission errors and existing files are preserved.
fn ensure_config(kind: CoreKind, path: &Path) -> Result<bool> {
    anyhow::ensure!(
        kind != CoreKind::Server,
        "Server instances require the v2 server adapter"
    );
    match fs::symlink_metadata(path) {
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("Inspect configuration {}", path.display()))
        }
    }
    let parent = path
        .parent()
        .context("Configuration needs a parent directory")?;
    let parent_existed = parent.exists();
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .with_context(|| format!("Create configuration directory {}", parent.display()))?;
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Create default configuration {}", path.display()))
        }
    };
    if !parent_existed {
        set_private(parent, 0o700)?;
    }
    set_private(path, 0o600)?;
    let template = astra_app::Document::template(kind);
    if let Err(error) = file
        .write_all(template.as_bytes())
        .and_then(|()| file.sync_all())
    {
        let _ = fs::remove_file(path);
        return Err(error).context("Write default configuration");
    }
    if kind == CoreKind::Core {
        if let Err(error) = ensure_routing_config(path) {
            let _ = fs::remove_file(path);
            return Err(error);
        }
    }
    Ok(true)
}

pub(crate) fn ensure_routing_config(core_path: &Path) -> Result<PathBuf> {
    let routing_path = astra_model::config::routing::routing_path_for(core_path);
    match fs::symlink_metadata(&routing_path) {
        Ok(_) => return Ok(routing_path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| {
                format!("Inspect routing configuration {}", routing_path.display())
            })
        }
    }
    let parent = routing_path
        .parent()
        .context("Routing configuration needs a parent directory")?;
    let parent_existed = parent.exists();
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .with_context(|| format!("Create configuration directory {}", parent.display()))?;
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&routing_path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(routing_path),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "Create default routing configuration {}",
                    routing_path.display()
                )
            })
        }
    };
    if !parent_existed {
        set_private(parent, 0o700)?;
    }
    set_private(&routing_path, 0o600)?;
    let template = match read_config(core_path) {
        Ok(core_text) => astra_app::Document::routing_template_for(&core_text),
        Err(_) => astra_app::Document::routing_template(),
    };
    if let Err(error) = file
        .write_all(template.as_bytes())
        .and_then(|()| file.sync_all())
    {
        let _ = fs::remove_file(&routing_path);
        return Err(error).context("Write default routing configuration");
    }
    Ok(routing_path)
}

pub(crate) fn read_routing_text_if_needed(
    core_path: &Path,
    core_text: &str,
) -> Result<Option<String>> {
    let config: astra_model::config::proxy::ProxyConfig = toml::from_str(core_text)?;
    if config.needs_routing() {
        Ok(Some(read_config(
            &astra_model::config::routing::routing_path_for(core_path),
        )?))
    } else {
        Ok(None)
    }
}

pub(crate) fn combined_digest_for_core(core_path: &Path, core_text: &str) -> Result<u64> {
    let routing = read_routing_text_if_needed(core_path, core_text)?;
    Ok(control::combined_config_digest(
        core_text,
        routing.as_deref(),
    ))
}

pub(crate) fn best_effort_digest_for_core(core_path: &Path, core_text: &str) -> u64 {
    combined_digest_for_core(core_path, core_text)
        .unwrap_or_else(|_| control::config_digest(core_text))
}

pub(super) fn instance_changed(
    instance: &SupervisedInstance,
    running: &Running,
    applied: Option<&astra_model::control::Applied>,
) -> bool {
    if instance.config != running.config_path {
        return true;
    }
    let Ok(core_text) = read_config(&instance.config) else {
        return true;
    };
    let routing_text = match instance.kind {
        CoreKind::Core => match read_routing_text_if_needed(&instance.config, &core_text) {
            Ok(routing) => routing,
            Err(_) => return true,
        },
        CoreKind::Server => None,
    };
    if let Some(applied) = applied {
        let canonical =
            fs::canonicalize(&instance.config).unwrap_or_else(|_| instance.config.clone());
        let digest = match instance.kind {
            CoreKind::Core => control::combined_config_digest(&core_text, routing_text.as_deref()),
            CoreKind::Server => control::config_digest(&core_text),
        };
        applied.path != canonical || applied.digest != digest
    } else {
        core_text != running.config || routing_text != running.routing_config
    }
}

impl Manager {
    fn notify(&self) {
        if let Some(publisher) = &self.publisher {
            publisher.publish(self);
        }
    }
    fn node_tags(&self, name: &str) -> Result<Vec<String>> {
        let instance = self.instance(name)?;
        anyhow::ensure!(instance.kind == CoreKind::Core, "Select a core instance");
        let mut tags = std::collections::BTreeSet::new();
        if let Ok(config) =
            read_config(&instance.config).and_then(|text| Ok(toml::from_str::<toml::Value>(&text)?))
        {
            if let Some(nodes) = config.get("outbounds").and_then(toml::Value::as_array) {
                tags.extend(
                    nodes
                        .iter()
                        .filter_map(|node| node.get("tag").and_then(toml::Value::as_str))
                        .filter(|tag| !tag.is_empty())
                        .map(str::to_owned),
                );
            }
            if let Some(groups) = config.get("proxy_groups").and_then(toml::Value::as_table) {
                tags.extend(
                    groups
                        .keys()
                        .filter(|name| !astra_model::groups::builtin(name))
                        .cloned(),
                );
            }
            tags.insert("PROXY".into());
        }
        Ok(tags.into_iter().collect())
    }
    fn diagnostic_plan(&self, name: &str) -> Result<DiagnosticPlan> {
        let instance = self.instance(name)?;
        anyhow::ensure!(
            instance.kind == CoreKind::Core,
            "Select a core instance for diagnostics"
        );
        let running = self.running.get(name);
        Ok(DiagnosticPlan {
            runtime_dir: self.runtime_dir.clone(),
            log_path: self.log(name)?,
            executable: self.bin.join(CoreKind::Core.binary()),
            config_path: running
                .map(|r| r.config_path.clone())
                .unwrap_or_else(|| instance.config.clone()),
            text: match running {
                Some(r) => r.config.clone(),
                None => read_config(&instance.config)?,
            },
            running: running.is_some(),
            control: running.map(|r| (self.socket(name), r.child.id())),
        })
    }
    #[cfg(test)]
    async fn load(home: PathBuf, bin: PathBuf) -> Result<Self> {
        Self::load_with_config(home.clone(), home.join("config"), bin).await
    }
    #[cfg(test)]
    async fn load_with_config(home: PathBuf, config_home: PathBuf, bin: PathBuf) -> Result<Self> {
        Self::load_with_runtime(home, config_home, bin, None).await
    }
    #[cfg(test)]
    async fn load_with_runtime(
        home: PathBuf,
        config_home: PathBuf,
        bin: PathBuf,
        runtime_dir: Option<PathBuf>,
    ) -> Result<Self> {
        private_dir(&home)?;
        let store = crate::database::Database::open(home.join("management.sqlite"), 10000)?;
        Self::load_with_store(home, config_home, bin, runtime_dir, store).await
    }
    async fn load_with_store(
        home: PathBuf,
        config_home: PathBuf,
        bin: PathBuf,
        runtime_dir: Option<PathBuf>,
        store: crate::database::Database,
    ) -> Result<Self> {
        let runtime_dir = runtime_dir.map_or_else(astra_platform::storage::runtime_root, Ok)?;
        private_dir(&runtime_dir)?;
        let runtime_dir = fs::canonicalize(runtime_dir)?;
        private_dir(&config_home)?;
        private_dir(&config_home.join("configs"))?;
        // Manager state opened without legacy registry migration.
        let stored = store.instances().await?;
        let mut instances = Vec::new();
        let mut log_levels = HashMap::new();
        for item in stored {
            if item.kind == CoreKind::Server {
                continue;
            }
            validate_name(&item.name)?;
            instances.push(SupervisedInstance {
                name: item.name.clone(),
                kind: item.kind,
                config: item.config,
            });
            log_levels.insert(item.name, item.log_level);
        }
        anyhow::ensure!(instances.len() <= 64, "Maximum 64 instances");
        let registry = Registry { instances };
        let runtime = RuntimeState { log_levels };
        Ok(Self {
            updates: updates::Updates::load(&home, &bin)?,
            publisher: None,
            store,
            home,
            config_home,
            runtime,
            runtime_dir,
            bin,
            registry,
            running: HashMap::new(),
            blocked: HashMap::new(),
            exits: HashMap::new(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            elevations: HashMap::new(),
            elevation_events: None,
        })
    }
    #[cfg(test)]
    async fn insert_test_instance(&mut self, instance: SupervisedInstance) -> Result<()> {
        self.store
            .add_instance(crate::store::StoredInstance {
                name: instance.name.clone(),
                kind: instance.kind,
                config: instance.config.clone(),
                log_level: self.level(&instance.name),
            })
            .await?;
        self.registry.instances.push(instance);
        Ok(())
    }
    fn instance(&self, name: &str) -> Result<SupervisedInstance> {
        if let Some(reason) = self.blocked.get(name) {
            bail!("Instance {name} awaits identity verification: {reason}; its process and record were retained. Use Force start to replace the previous session");
        }
        self.registered_instance(name)
    }
    fn registered_instance(&self, name: &str) -> Result<SupervisedInstance> {
        self.registry
            .instances
            .iter()
            .find(|i| i.name == name)
            .cloned()
            .ok_or_else(|| {
                crate::error::message(
                    astra_ipc::management::v2::ErrorCode::NotFound,
                    "Unknown instance",
                )
            })
    }
    fn socket(&self, name: &str) -> PathBuf {
        self.home.join(format!("{name}.sock"))
    }
    /// The newest session file of an instance, where writers append; created
    /// when the instance has none yet.
    fn log(&self, name: &str) -> Result<PathBuf> {
        Ok(astra_platform::log_sessions::latest_or_new(
            &self.home, name,
        )?)
    }
    /// Begin a log session for a core process about to start.
    pub(crate) fn new_log(&self, name: &str) -> Result<PathBuf> {
        Ok(astra_platform::log_sessions::new_session(&self.home, name)?)
    }
    /// The end of the current session, for startup errors.
    fn tail(&self, name: &str, limit: u64) -> String {
        astra_platform::log_sessions::current(&self.home, name)
            .map(|path| log_tail(&path, limit))
            .unwrap_or_default()
    }
    fn reap(&mut self) -> Result<()> {
        let mut exited = vec![];
        for (name, run) in &mut self.running {
            if let Some(status) = run.child.try_wait()? {
                exited.push((name.clone(), status));
            }
        }
        for (name, status) in exited {
            self.running.remove(&name);
            self.forget_process(&name)?;
            self.exits.insert(name.clone(), format!("Exited: {status}"));
            // This socket belongs to the child we just reaped, never to an arbitrary PID.
            let _ = astra_platform::platform::recover_stale_endpoint(&self.socket(&name));
        }
        Ok(())
    }
    async fn validate(&self, kind: CoreKind, path: &Path) -> Result<()> {
        self.validate_text(kind, path, &read_config(path)?).await
    }
    async fn validate_text(&self, kind: CoreKind, path: &Path, text: &str) -> Result<()> {
        astra_ipc::progress::report("Validate configuration", path.display().to_string());
        use tokio::io::AsyncWriteExt;
        let output = timeout(Duration::from_secs(20), async {
            let mut child = core_process(self.bin.join(kind.binary()), &self.runtime_dir)
                .arg("--check-stdin")
                .arg(path)
                .env_remove("ASTRA_CONTROL_SOCKET")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()?;
            let mut stdin = child.stdin.take().context("Missing validation input")?;
            stdin.write_all(text.as_bytes()).await?;
            drop(stdin);
            child
                .wait_with_output()
                .await
                .context("Configuration check failed")
        })
        .await
        .context("Configuration check timed out")??;
        anyhow::ensure!(
            output.status.success(),
            "Configuration invalid:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }
    async fn validate_routing_text(&self, core_path: &Path, text: &str) -> Result<()> {
        astra_ipc::progress::report(
            "Validate routing configuration",
            core_path.display().to_string(),
        );
        use tokio::io::AsyncWriteExt;
        let output = timeout(Duration::from_secs(20), async {
            let mut child = core_process(self.bin.join(CoreKind::Core.binary()), &self.runtime_dir)
                .arg("--check-routing-stdin")
                .arg(core_path)
                .env_remove("ASTRA_CONTROL_SOCKET")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()?;
            let mut stdin = child.stdin.take().context("Missing validation input")?;
            stdin.write_all(text.as_bytes()).await?;
            drop(stdin);
            child
                .wait_with_output()
                .await
                .context("Routing configuration check failed")
        })
        .await
        .context("Routing configuration check timed out")??;
        anyhow::ensure!(
            output.status.success(),
            "Routing configuration invalid:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }
    async fn start(&mut self, name: &str) -> Result<()> {
        self.start_with_recovery(name, false).await
    }
    async fn start_with_recovery(&mut self, name: &str, force: bool) -> Result<()> {
        self.start_with_policy(name, force, true).await
    }
    async fn start_with_policy(&mut self, name: &str, force: bool, allow_uac: bool) -> Result<()> {
        self.reap()?;
        if let Some(running) = self.running.get(name) {
            let status = control::request(&self.socket(name), Command::Status)
                .await
                .with_context(|| format!("Instance is unavailable: {name}"))?;
            anyhow::ensure!(
                Some(status.pid) == running.child.id(),
                "Core PID mismatch: {name}"
            );
            return Ok(());
        }
        let instance = if force {
            self.registered_instance(name)?
        } else {
            self.instance(name)?
        };
        // Recheck at spawn as well so silent starts can never reach UAC.
        anyhow::ensure!(
            allow_uac || !self.needs_elevation(&instance)? || Self::elevation_service_installed()?,
            "Silent startup requires manual action: {name} needs administrator permission for TUN or application routing; register the Windows privilege service or start it in the TUI"
        );
        self.validate(instance.kind, &instance.config).await?;
        astra_ipc::progress::counted("Start instance", name.to_owned(), 0, 1);
        self.start_with_options(name, None, force, allow_uac)
            .await?;
        astra_ipc::progress::counted("Instance ready", name.to_owned(), 1, 1);
        Ok(())
    }
    fn needs_elevation(&self, instance: &SupervisedInstance) -> Result<bool> {
        #[cfg(windows)]
        return Ok(instance.kind == CoreKind::Core
            && (astra_platform::runtime::load_overrides_in(&self.runtime_dir, &instance.config)?
                .tun
                == Some(true)
                || toml::from_str::<toml::Table>(&read_config(&instance.config)?)?
                    .get("process_bindings")
                    .and_then(toml::Value::as_table)
                    .is_some_and(|bindings| !bindings.is_empty()))
            && !astra_platform::elevation::is_elevated()?);
        #[cfg(not(windows))]
        {
            let _ = instance;
            Ok(false)
        }
    }
    fn elevation_service_installed() -> Result<bool> {
        #[cfg(windows)]
        return Ok(astra_platform::windows_service::installed()?);
        #[cfg(not(windows))]
        Ok(false)
    }
    /// Launch a Windows TUN proxy through the registered service or UAC.
    /// `replaces` is a core the replacement waits for before binding endpoints.
    #[cfg(windows)]
    async fn spawn_elevated(&self, name: &str, replaces: Option<u32>) -> Result<ManagedChild> {
        self.spawn_elevated_with_policy(name, replaces, true).await
    }
    #[cfg(windows)]
    async fn spawn_elevated_with_policy(
        &self,
        name: &str,
        replaces: Option<u32>,
        allow_uac: bool,
    ) -> Result<ManagedChild> {
        let instance = self.instance(name)?;
        let exe = self.bin.join(instance.kind.binary());
        // A replacement is a new process: give it its own session, which is
        // dropped again if authorization is refused before it writes.
        let session = replaces.map(|_| self.new_log(name)).transpose()?;
        let log = self.log(name)?;
        let mut args = astra_platform::elevation::core_arguments_in(
            &fs::canonicalize(&instance.config)?,
            Some(&self.socket(name)),
            &log,
            self.level(name).as_str(),
            replaces,
            &self.runtime_dir,
        )?;
        args.push(
            serde_json::to_string(&astra_platform::lifecycle::capture(std::process::id())?)?.into(),
        );
        let method = astra_platform::elevation::LaunchMethod::preferred(allow_uac)?;
        if method == astra_platform::elevation::LaunchMethod::Service {
            astra_ipc::progress::report("Starting with Windows service", name.to_owned());
        } else {
            astra_ipc::progress::report(
                "Waiting for administrator approval",
                format!("{name} · approve the Windows UAC prompt for network routing"),
            );
        }
        let progress = astra_ipc::progress::sender();
        let name = name.to_owned();
        let spawned = tokio::task::spawn_blocking(move || {
            method.spawn_with_warning(&exe, &args, |warning| {
                report_windows_elevation_warning(&log, &name, progress.as_ref(), warning);
            })
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|result| result.map_err(anyhow::Error::from));
        if spawned.is_err() {
            if let Some(session) = &session {
                astra_platform::log_sessions::discard_if_empty(session);
            }
        }
        Ok(ManagedChild::Elevated(spawned?))
    }
    /// Start a core, or adopt `prepared`: a replacement authorized through the
    /// service or UAC that binds the endpoint once its predecessor exits.
    async fn start_with(&mut self, name: &str, prepared: Option<ManagedChild>) -> Result<()> {
        self.start_with_options(name, prepared, false, true).await
    }
    async fn start_with_options(
        &mut self,
        name: &str,
        prepared: Option<ManagedChild>,
        force: bool,
        allow_uac: bool,
    ) -> Result<()> {
        self.reap()?;
        anyhow::ensure!(
            !self.running.contains_key(name),
            "Instance is already running"
        );
        astra_ipc::progress::report("Start core", name.to_owned());
        let instance = if force {
            self.registered_instance(name)?
        } else {
            self.instance(name)?
        };
        let socket = self.socket(name);
        let adopted = prepared.is_some();
        let config = read_config(&instance.config)?;
        if !adopted {
            if force {
                self.replace_session(name)?;
            } else {
                prepare_control_endpoint(&socket).await?;
            }
            // Each fresh start is a new session; an adopted replacement
            // already writes to the session it was given.
            self.new_log(name)?;
        }
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.log(name)?)?;
        #[cfg(windows)]
        let elevate = adopted || self.needs_elevation(&instance)?;
        #[cfg(not(windows))]
        let elevate = false;
        anyhow::ensure!(
            !elevate || adopted || allow_uac || Self::elevation_service_installed()?,
            "Silent startup requires manual action: {name} needs administrator permission for TUN or application routing; register the Windows privilege service or start it in the TUI"
        );
        #[cfg(windows)]
        let elevated = match prepared {
            Some(child) => Some(child),
            None if elevate => Some(
                self.spawn_elevated_with_policy(name, None, allow_uac)
                    .await?,
            ),
            None => None,
        };
        #[cfg(not(windows))]
        let elevated = prepared;
        let child = if let Some(child) = elevated {
            child
        } else {
            ManagedChild::Normal(Box::new(OwnedChild::new(
                core_process(self.bin.join(instance.kind.binary()), &self.runtime_dir)
                    .arg(&instance.config)
                    .env("ASTRA_CONTROL_SOCKET", &socket)
                    .env("ASTRA_LOG_LEVEL", self.level(name).as_str())
                    .env(
                        "ASTRA_SERVICE_OWNER",
                        serde_json::to_string(&astra_platform::lifecycle::capture(
                            std::process::id(),
                        )?)?,
                    )
                    .stdin(Stdio::null())
                    .stdout(log.try_clone()?)
                    .stderr(log)
                    .kill_on_drop(false)
                    .spawn()?,
            )))
        };
        let routing_config = if instance.kind == CoreKind::Core {
            read_routing_text_if_needed(&instance.config, &config)
                .ok()
                .flatten()
        } else {
            None
        };
        self.running.insert(
            name.to_owned(),
            Running {
                child,
                config,
                routing_config,
                config_path: instance.config.clone(),
            },
        );
        self.exits.remove(name);
        self.notify();
        let ready_started = tokio::time::Instant::now();
        let mut last_progress = tokio::time::Instant::now() - Duration::from_secs(1);
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(if elevate { 30 } else { 10 });
        while tokio::time::Instant::now() < deadline {
            if last_progress.elapsed() >= Duration::from_millis(300) {
                astra_ipc::progress::report(
                    "Wait for core readiness",
                    format!("{} · {:.1}s", name, ready_started.elapsed().as_secs_f64()),
                );
                last_progress = tokio::time::Instant::now();
            }
            self.reap()?;
            let Some(run) = self.running.get(name) else {
                bail!("Core exited during startup:\n{}", self.tail(name, 2048));
            };
            if let Ok(status) = control::request(&socket, Command::Status).await {
                anyhow::ensure!(Some(status.pid) == run.child.id(), "Core PID mismatch");
                if let Err(error) = self.commit_process(name).await {
                    let cleanup = self.stop(name).await;
                    return Err(error).context(format!(
                        "Core readiness could not be committed; candidate cleanup: {cleanup:?}"
                    ));
                }
                return Ok(());
            }
            sleep(Duration::from_millis(50)).await;
        }
        self.stop(name).await?;
        bail!("Core did not become ready:\n{}", self.tail(name, 2048))
    }
    async fn reload(&mut self, name: &str, path: &Path) -> Result<()> {
        astra_ipc::progress::report("Reload core", name.to_owned());
        let i = self.instance(name)?;
        self.validate(i.kind, path).await?;
        let status = control::request(
            &self.socket(name),
            Command::Reload {
                path: Some(path.to_owned()),
            },
        )
        .await?;
        let core_text = read_config(path)?;
        let routing_config = if i.kind == CoreKind::Core {
            read_routing_text_if_needed(path, &core_text).ok().flatten()
        } else {
            None
        };
        let run = self
            .running
            .get_mut(name)
            .context("Instance is not running")?;
        anyhow::ensure!(run.child.id() == Some(status.pid), "Core PID mismatch");
        run.config = core_text;
        run.routing_config = routing_config;
        run.config_path = path.to_owned();
        self.commit_process(name).await?;
        Ok(())
    }
    async fn stop(&mut self, name: &str) -> Result<()> {
        self.stop_core(name, true).await
    }
    /// `release_endpoint` is false when an approved replacement is waiting:
    /// it binds the endpoint as soon as this core exits, so the marker must
    /// not be removed after it (a stale one is recovered by its bind).
    async fn stop_core(&mut self, name: &str, release_endpoint: bool) -> Result<()> {
        astra_ipc::progress::report("Drain and stop core", name.to_owned());
        self.reap()?;
        self.instance(name)?;
        if !self.running.contains_key(name) {
            return Ok(());
        }
        // Acknowledged IPC stop uses the same drain path as SIGTERM.
        let command = self.running[name].child.stop_command();
        let response = control::request(&self.socket(name), command).await;
        let run = self.running.get_mut(name).unwrap();
        if response.is_err() {
            // Only terminate an owned child, never a persisted PID.
            run.child.kill().await?;
        }
        let state = match timeout(Duration::from_secs(30), run.child.wait()).await {
            Err(_) => {
                run.child.kill().await?;
                "Stopped (drain timeout; forced)"
            }
            Ok(result) => {
                result?;
                if response.is_err() {
                    "Stopped (IPC unavailable; forced)"
                } else {
                    "Stopped"
                }
            }
        };
        self.exits.insert(name.to_owned(), state.into());
        self.running.remove(name);
        self.forget_process(name)?;
        self.notify();
        if release_endpoint {
            let _ = astra_platform::platform::recover_stale_endpoint(&self.socket(name));
        }
        Ok(())
    }
    #[cfg(windows)]
    async fn elevate_runtime_tun(
        &mut self,
        name: &str,
        allow_uac: bool,
    ) -> Result<astra_model::runtime::Snapshot> {
        let previous_pid = self
            .running
            .get(name)
            .and_then(|running| running.child.id());
        let instance = self.instance(name)?;
        let socket = self.socket(name);
        let active = control::config_snapshot(&socket).await?;
        let identity = control::identity(&socket).await?;
        let core_text = read_config(&instance.config)?;
        let expected_digest = combined_digest_for_core(&instance.config, &core_text)?;
        anyhow::ensure!(
            active.path == fs::canonicalize(&instance.config)?
                && active.text == core_text
                && identity
                    .applied
                    .as_ref()
                    .is_some_and(|applied| applied.digest == expected_digest),
            "Configuration changed on disk; reload it before requesting an elevated TUN restart"
        );
        let previous =
            astra_platform::runtime::load_overrides_in(&self.runtime_dir, &instance.config)?;
        let mut next = previous.clone();
        next.tun = Some(true);
        let path = astra_platform::storage::runtime_path_in(
            &self.runtime_dir,
            &instance.config,
            "overrides",
        )?;
        // Prepare through the service (or UAC if absent) while the current core
        // keeps serving. Authorization failure leaves its runtime state unchanged.
        let replacement = self
            .spawn_elevated_with_policy(name, previous_pid, allow_uac)
            .await
            .context("TUN was not enabled; the running core was left unchanged")?;
        astra_ipc::progress::report(
            "Restart with TUN",
            "Handing over to the administrator core (the profile is unchanged)",
        );
        // The replacement reads the switches only after the old core exits.
        astra_platform::storage::write_json(&path, &next)?;
        let result: Result<astra_model::runtime::Snapshot> = async {
            // An early return drops (and so terminates) the replacement.
            self.stop_core(name, false).await?;
            self.start_with_options(name, Some(replacement), false, allow_uac)
                .await?;
            let snapshot =
                control::runtime(&self.socket(name), astra_model::runtime::Command::Snapshot)
                    .await?;
            anyhow::ensure!(
                self.running.get(name).and_then(|r| r.child.id()) == Some(snapshot.pid),
                "Core PID changed during elevated restart"
            );
            Ok(snapshot)
        }
        .await;
        if let Err(error) = result {
            astra_platform::storage::write_json(&path, &previous)
                .context("Restore previous runtime switches after rejected TUN restart")?;
            self.recover_handover(name, previous_pid, allow_uac)
                .await
                .context("Restore previous proxy core after rejected TUN restart")?;
            return Err(error);
        }
        result
    }
    /// After a failed handover, stop a replacement that came up and bring the
    /// instance back if nothing is serving it.
    #[cfg(windows)]
    async fn recover_handover(
        &mut self,
        name: &str,
        previous_pid: Option<u32>,
        allow_uac: bool,
    ) -> Result<()> {
        let _ = self.reap();
        if self.running.contains_key(name)
            && self
                .running
                .get(name)
                .and_then(|running| running.child.id())
                != previous_pid
        {
            self.stop(name).await.context("Stop the replacement core")?;
        }
        if !self.running.contains_key(name) {
            self.start_with_options(name, None, false, allow_uac)
                .await?;
        }
        self.notify();
        Ok(())
    }
    /// Prepare an elevated TUN proxy through the service or UAC while the
    /// current core still serves, so its listeners close only for the drain
    /// and handover rather than during authorization. Returns
    /// false when the plain stop/start path applies.
    #[cfg(windows)]
    async fn restart_elevated(&mut self, name: &str) -> Result<bool> {
        self.reap()?;
        let instance = self.instance(name)?;
        let Some(previous_pid) = self.running.get(name).and_then(|r| r.child.id()) else {
            return Ok(false);
        };
        if instance.kind != CoreKind::Core
            || astra_platform::runtime::load_overrides_in(&self.runtime_dir, &instance.config)?.tun
                != Some(true)
            || astra_platform::elevation::is_elevated()?
        {
            return Ok(false);
        }
        let replacement = self
            .spawn_elevated(name, Some(previous_pid))
            .await
            .context("Restart could not be authorized; the running core was left unchanged")?;
        astra_ipc::progress::report("Restart with TUN", "Handing over to the administrator core");
        let result: Result<()> = async {
            // An early return drops (and so terminates) the replacement.
            self.stop_core(name, false).await?;
            self.start_with(name, Some(replacement)).await
        }
        .await;
        if let Err(error) = result {
            self.recover_handover(name, Some(previous_pid), true)
                .await
                .context("Restore core after failed restart")?;
            return Err(error);
        }
        Ok(true)
    }
    async fn stop_all(&mut self) -> Result<()> {
        let mut failures: Vec<_> = self
            .blocked
            .iter()
            .map(|(name, reason)| {
                format!("{name}: identity unverified ({reason}); retained without signalling")
            })
            .collect();
        if let Err(error) = self.reap() {
            failures.push(format!("observe cores: {error:#}"));
        }
        let names: Vec<_> = self
            .registry
            .instances
            .iter()
            .filter(|i| i.kind == CoreKind::Core && self.running.contains_key(&i.name))
            .map(|i| i.name.clone())
            .collect();
        let endpoints: Vec<_> = names
            .iter()
            .map(|name| (self.socket(name), self.running[name].child.stop_command()))
            .collect();
        let responses = futures_util::future::join_all(
            endpoints
                .into_iter()
                .map(|(socket, command)| async move { control::request(&socket, command).await }),
        )
        .await;
        let mut waits = Vec::new();
        for (name, response) in names.into_iter().zip(responses) {
            let Some(mut run) = self.running.remove(&name) else {
                continue;
            };
            waits.push(async move {
                let outcome = async {
                    if response.is_err() {
                        run.child.kill().await?;
                    }
                    match timeout(Duration::from_secs(30), run.child.wait()).await {
                        Ok(result) => {
                            result?;
                        }
                        Err(_) => run.child.kill().await?,
                    }
                    Ok::<(), std::io::Error>(())
                }
                .await;
                (name, run, outcome)
            });
        }
        for (name, run, outcome) in futures_util::future::join_all(waits).await {
            match outcome {
                Ok(()) => {
                    let _ = astra_platform::platform::recover_stale_endpoint(&self.socket(&name));
                    if let Err(error) = self.forget_process(&name) {
                        failures.push(format!("{name} identity cleanup: {error:#}"));
                    }
                    self.exits.insert(name, "Stopped".into());
                }
                Err(error) => {
                    failures.push(format!("{name}: {error:#}"));
                    self.running.insert(name, run);
                }
            }
        }
        self.notify();
        anyhow::ensure!(
            failures.is_empty(),
            "Shutdown incomplete: {}",
            failures.join("; ")
        );
        Ok(())
    }
    fn level(&self, name: &str) -> LogLevel {
        self.runtime
            .log_levels
            .get(name)
            .copied()
            .unwrap_or_default()
    }
    fn check_name(&self, name: &str) -> Result<()> {
        validate_name(name)?;
        anyhow::ensure!(
            !self
                .registry
                .instances
                .iter()
                .any(|instance| instance.name.eq_ignore_ascii_case(name)),
            "Instance name already exists"
        );
        anyhow::ensure!(self.registry.instances.len() < 64, "Maximum 64 instances");
        Ok(())
    }
    async fn add(&mut self, mut i: SupervisedInstance) -> Result<String> {
        anyhow::ensure!(
            i.kind != CoreKind::Server,
            "Server instances require the v2 server adapter"
        );
        self.check_name(&i.name)?;
        ensure_config(i.kind, &i.config)?;
        i.config = fs::canonicalize(&i.config)?;
        self.validate(i.kind, &i.config).await?;
        let stored = crate::store::StoredInstance {
            name: i.name.clone(),
            kind: i.kind,
            config: i.config.clone(),
            log_level: self.level(&i.name),
        };
        self.registry.instances.push(i);
        if let Err(e) = self.store.add_instance(stored).await {
            self.registry.instances.pop();
            return Err(e);
        }
        self.notify();
        Ok("Instance added".into())
    }
    async fn create(&mut self, name: String, kind: CoreKind) -> Result<String> {
        anyhow::ensure!(
            kind != CoreKind::Server,
            "Server instances require the v2 server adapter"
        );
        self.check_name(&name)?;
        let directory = self.config_home.join("configs");
        private_dir(&directory)?;
        let config = directory.join(format!("{name}.toml"));
        ensure_config(kind, &config)?;
        self.add(SupervisedInstance { name, kind, config }).await
    }
    async fn save_typed(
        &mut self,
        name: String,
        original: String,
        text: String,
    ) -> Result<astra_ipc::management::v2::SaveOutcome> {
        anyhow::ensure!(text.len() <= CONFIG_LIMIT, "Configuration exceeds 480 KiB");
        let instance = self.instance(&name)?;
        anyhow::ensure!(
            read_config(&instance.config)? == original,
            crate::error::message(
                astra_ipc::management::v2::ErrorCode::Conflict,
                "Conflict: file changed on disk; reopen before editing"
            )
        );
        self.validate_text(instance.kind, &instance.config, &text)
            .await?;
        anyhow::ensure!(
            read_config(&instance.config)? == original,
            crate::error::message(
                astra_ipc::management::v2::ErrorCode::Conflict,
                "Conflict: file changed during validation; reopen before editing"
            )
        );
        astra_ipc::progress::report(
            "Save configuration",
            "Validation passed; writing private backup and atomic replacement",
        );
        let backups = self.home.join("backups");
        private_dir(&backups)?;
        atomic_write(
            &backups.join(format!("{name}.toml.bak")),
            original.as_bytes(),
        )?;
        atomic_write(&instance.config, text.as_bytes())?;
        self.reload_or_rollback(&name, &instance.config, &instance.config, &original)
            .await
    }
    async fn save_routing(
        &mut self,
        name: String,
        original: String,
        text: String,
    ) -> Result<astra_ipc::management::v2::SaveOutcome> {
        anyhow::ensure!(text.len() <= CONFIG_LIMIT, "Configuration exceeds 480 KiB");
        let instance = self.instance(&name)?;
        anyhow::ensure!(
            instance.kind == CoreKind::Core,
            crate::error::message(
                astra_ipc::management::v2::ErrorCode::Unsupported,
                "Server instances do not have routing configuration"
            )
        );
        let routing_path = astra_model::config::routing::routing_path_for(&instance.config);
        anyhow::ensure!(
            read_config(&routing_path)? == original,
            crate::error::message(
                astra_ipc::management::v2::ErrorCode::Conflict,
                "Conflict: file changed on disk; reopen before editing"
            )
        );
        astra_app::Document::validate_routing_structure(&text)?;
        self.validate_routing_text(&instance.config, &text).await?;
        anyhow::ensure!(
            read_config(&routing_path)? == original,
            crate::error::message(
                astra_ipc::management::v2::ErrorCode::Conflict,
                "Conflict: file changed during validation; reopen before editing"
            )
        );
        astra_ipc::progress::report(
            "Save routing configuration",
            "Validation passed; writing private backup and atomic replacement",
        );
        let backups = self.home.join("backups");
        private_dir(&backups)?;
        atomic_write(
            &backups.join(format!("{name}.routing.toml.bak")),
            original.as_bytes(),
        )?;
        atomic_write(&routing_path, text.as_bytes())?;
        self.reload_or_rollback(&name, &instance.config, &routing_path, &original)
            .await
    }
    async fn reload_or_rollback(
        &mut self,
        name: &str,
        core_path: &Path,
        write_path: &Path,
        original: &str,
    ) -> Result<astra_ipc::management::v2::SaveOutcome> {
        use crate::save::{failed, outcome};
        use astra_ipc::management::v2::SaveState;
        let running = self.running.contains_key(name);
        if running {
            if let Err(error) = self.reload(name, core_path).await {
                if let Err(restore) = atomic_write(write_path, original.as_bytes()) {
                    return Err(failed(SaveState::RecoveryFailed,None,None,format!("Reload failed: {error:#}; source restoration failed: {restore:#}. Draft and backup retained")));
                }
                if let Err(restore) = self.reload(name, core_path).await {
                    return Err(failed(SaveState::OutcomeUnknown,Some(false),None,format!("Reload failed: {error:#}; original file restored, but runtime restoration could not be confirmed: {restore:#}. Draft retained")));
                }
                let mut failure=outcome(SaveState::Restored,Some(false),Some(false),format!("Reload failed: {error:#}; original file and runtime restored; draft retained"));
                failure.recovery = Some("Previous source and runtime confirmed".into());
                return Err(crate::save::SaveFailure {
                    outcome: failure,
                    source: None,
                }
                .into());
            }
        }
        self.notify();
        let message = if !running {
            "Validated and saved; instance stopped; configuration applies on next start. Previous file: state directory backups/"
        } else {
            "Validated and saved; new connections use the reloaded configuration. Previous file: state directory backups/"
        };
        Ok(outcome(
            if running {
                SaveState::Applied
            } else {
                SaveState::NextStart
            },
            Some(true),
            Some(running),
            message,
        ))
    }
    pub(super) async fn execute(&mut self, command: SupervisorCommand) -> Result<SupervisorResult> {
        self.reap()?;
        match command {
            SupervisorCommand::UpdateTransaction(request) => Ok(SupervisorResult::UpdateStatus(
                Box::new(self.update_transaction(request).await?),
            )),
            SupervisorCommand::Runtime {
                name,
                command,
                expected_pid,
            } => Ok(SupervisorResult::Runtime(
                self.execute_runtime(name, command, expected_pid).await?,
            )),
            SupervisorCommand::PrepareElevation { name, expected_pid } => {
                Ok(SupervisorResult::ElevationOffer(
                    self.execute_prepare_elevation(name, expected_pid).await?,
                ))
            }
            SupervisorCommand::CancelElevation { name, ticket } => Ok(SupervisorResult::Done(
                self.execute_cancel_elevation(name, ticket).await?,
            )),
            SupervisorCommand::Add(i) => Ok(SupervisorResult::Done(self.add(i).await?)),
            SupervisorCommand::Create { name, kind } => {
                Ok(SupervisorResult::Done(self.create(name, kind).await?))
            }
            SupervisorCommand::ExplainRoute { name, request } => {
                Ok(SupervisorResult::RouteExplanation(
                    self.execute_explain_route(name, request).await?,
                ))
            }
            SupervisorCommand::SetLogLevel { name, level } => Ok(SupervisorResult::Done(
                self.execute_set_log_level(name, level).await?,
            )),
            SupervisorCommand::Remove(name) => {
                Ok(SupervisorResult::Done(self.execute_remove(name).await?))
            }
            SupervisorCommand::Start(name) => {
                Ok(SupervisorResult::Done(self.execute_start(name).await?))
            }
            SupervisorCommand::MaintenanceRestore(names) => {
                let allowed: HashSet<_> = names.iter().cloned().collect();
                anyhow::ensure!(
                    allowed.len() == names.len(),
                    "Duplicate maintenance instance"
                );
                for name in &names {
                    let instance = self.instance(name)?;
                    self.validate(instance.kind, &instance.config).await?;
                }
                for name in names {
                    if self.running.contains_key(&name) {
                        continue;
                    }
                    #[cfg(windows)]
                    if let Some(process) = astra_ipc::management::maintenance::read(&self.home)?
                        .and_then(|r| r.candidates.get(&name).cloned())
                    {
                        let socket = self.socket(&name);
                        let identity = timeout(Duration::from_secs(30), async {
                            loop {
                                if let Ok(identity) = control::identity(&socket).await {
                                    break Ok::<_, anyhow::Error>(identity);
                                }
                                anyhow::ensure!(
                                    astra_platform::lifecycle::matches_live(&process)?,
                                    "Authorized TUN candidate exited"
                                );
                                sleep(Duration::from_millis(50)).await;
                            }
                        })
                        .await
                        .context("Authorized TUN candidate did not become ready")??;
                        anyhow::ensure!(
                            identity.process == process,
                            "Maintenance TUN process identity mismatch"
                        );
                        let instance = self.instance(&name)?;
                        anyhow::ensure!(
                            identity
                                .applied
                                .as_ref()
                                .is_some_and(|a| fs::canonicalize(&a.path).ok()
                                    == fs::canonicalize(&instance.config).ok()),
                            "Maintenance TUN configuration mismatch"
                        );
                        self.start_with_options(
                            &name,
                            Some(ManagedChild::Reattached(recovery::Reattached {
                                identity,
                                endpoint: socket,
                            })),
                            false,
                            false,
                        )
                        .await?;
                    }
                    if !self.running.contains_key(&name) {
                        self.start_with_options(&name, None, false, false).await?;
                    }
                }
                Ok(SupervisorResult::Done(
                    "Maintenance instances restored".into(),
                ))
            }
            SupervisorCommand::StartSilent(name) => {
                self.start_with_policy(&name, false, false).await?;
                Ok(SupervisorResult::Done("Started".into()))
            }
            SupervisorCommand::ForceStart(name) => Ok(SupervisorResult::Done(
                self.execute_force_start(name).await?,
            )),
            SupervisorCommand::Stop(name) => {
                Ok(SupervisorResult::Done(self.execute_stop(name).await?))
            }
            SupervisorCommand::UpdateSubscriptions(name) => Ok(SupervisorResult::Done(
                self.execute_update_subscriptions(name).await?,
            )),
            SupervisorCommand::Reload(name) => {
                Ok(SupervisorResult::Done(self.execute_reload(name).await?))
            }
            SupervisorCommand::Restart(name) => {
                Ok(SupervisorResult::Done(self.execute_restart(name).await?))
            }
            SupervisorCommand::SetConfig { name, path } => Ok(SupervisorResult::Done(
                self.execute_set_config(name, path).await?,
            )),
            SupervisorCommand::PrepareConfig(name) => Ok(SupervisorResult::Done(
                self.execute_prepare_config(name).await?,
            )),
            SupervisorCommand::Save {
                name,
                original,
                text,
            } => Ok(SupervisorResult::Save(
                self.save_typed(name, original, text).await?,
            )),
            SupervisorCommand::SaveRouting {
                name,
                original,
                text,
            } => Ok(SupervisorResult::Save(
                self.save_routing(name, original, text).await?,
            )),
            SupervisorCommand::CloneConfig { name, destination } => Ok(SupervisorResult::Done(
                self.execute_clone_config(name, destination).await?,
            )),
            SupervisorCommand::Validate(name) => {
                Ok(SupervisorResult::Done(self.execute_validate(name).await?))
            }
            SupervisorCommand::Shutdown => {
                Ok(SupervisorResult::Done(self.execute_shutdown().await?))
            }
        }
    }

    async fn execute_runtime(
        &mut self,
        name: String,
        command: astra_model::runtime::Command,
        expected_pid: Option<u32>,
    ) -> Result<astra_model::runtime::Snapshot> {
        self.execute_runtime_with_policy(name, command, expected_pid, true)
            .await
    }

    async fn execute_runtime_with_policy(
        &mut self,
        name: String,
        command: astra_model::runtime::Command,
        expected_pid: Option<u32>,
        allow_uac: bool,
    ) -> Result<astra_model::runtime::Snapshot> {
        #[cfg(not(windows))]
        let _ = allow_uac;
        let instance = self.instance(&name)?;
        anyhow::ensure!(
            instance.kind == CoreKind::Core,
            "Runtime controls require a core instance"
        );
        let running = self.running.get(&name).context("Instance is not running")?;
        let expected = running.child.id();
        anyhow::ensure!(
            expected_pid.is_none() || expected_pid == expected,
            "Core PID changed; refresh before changing runtime state"
        );
        let response = control::runtime(&self.socket(&name), command.clone()).await;
        #[cfg(windows)]
        if matches!(command, astra_model::runtime::Command::Tun(true))
            && response
                .as_ref()
                .is_err_and(|error| error.to_string().contains("administrator permission"))
        {
            return self.elevate_runtime_tun(&name, allow_uac).await;
        }
        let snapshot = response?;
        anyhow::ensure!(
            Some(snapshot.pid) == expected,
            "Core PID changed; retry the operation"
        );
        Ok(snapshot)
    }

    async fn execute_prepare_elevation(
        &mut self,
        name: String,
        expected_pid: Option<u32>,
    ) -> Result<serde_json::Value> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            elevation::prepare(self, name, expected_pid).await
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (name, expected_pid);
            bail!("TUN elevation is supported on Linux only")
        }
    }

    async fn execute_cancel_elevation(&mut self, name: String, ticket: String) -> Result<String> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            elevation::cancel(self, &name, &ticket)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (name, ticket);
            Ok("Elevation cancelled".into())
        }
    }

    #[cfg(test)]
    async fn list(&mut self) -> Result<Vec<SupervisedRow>> {
        let mut rows = Vec::new();
        for i in &self.registry.instances {
            let details = self.details(i);
            let status = if self.running.contains_key(&i.name) {
                control::request(&self.socket(&i.name), Command::Status)
                    .await
                    .ok()
            } else {
                None
            };
            let run = self.running.get(&i.name);
            rows.push(SupervisedRow {
                instance: i.clone(),
                pid: run.and_then(|r| r.child.id()),
                state: if run.is_some() {
                    if status.is_some() {
                        "Running"
                    } else {
                        "Unresponsive"
                    }
                    .into()
                } else {
                    self.exits.get(&i.name).cloned().unwrap_or("Stopped".into())
                },
                uptime: status.as_ref().map(|s| s.uptime_secs).unwrap_or(0),
                changed: run.is_some_and(|r| {
                    instance_changed(i, r, status.as_ref().and_then(|s| s.applied.as_ref()))
                }),
                details,
            });
        }
        Ok(rows)
    }

    async fn execute_explain_route(
        &mut self,
        name: String,
        request: astra_model::RouteRequest,
    ) -> Result<astra_model::control::RouteExplanation> {
        anyhow::ensure!(
            self.instance(&name)?.kind == CoreKind::Core,
            "Select a core instance"
        );
        let running = self
            .running
            .get(&name)
            .context("Start the core instance before querying a route")?;
        let explanation = control::explain_route(&self.socket(&name), request).await?;
        anyhow::ensure!(
            Some(explanation.pid) == running.child.id(),
            "Core PID mismatch"
        );
        Ok(explanation)
    }

    async fn execute_set_log_level(
        &mut self,
        name: String,
        level: astra_model::logging::LogLevel,
    ) -> Result<String> {
        self.instance(&name)?;
        let previous = self.level(&name);
        if self.running.contains_key(&name) {
            control::request(&self.socket(&name), Command::SetLogLevel(level))
                .await
                .context("Update core log level")?;
        }
        self.runtime.log_levels.insert(name.clone(), level);
        if let Err(error) = self.store.set_instance_log_level(&name, level).await {
            self.runtime.log_levels.insert(name.clone(), previous);
            if self.running.contains_key(&name) {
                let _ = control::request(&self.socket(&name), Command::SetLogLevel(previous)).await;
            }
            return Err(error);
        }
        self.notify();
        Ok(level.as_str().into())
    }

    async fn execute_remove(&mut self, name: String) -> Result<String> {
        anyhow::ensure!(
            !self.running.contains_key(&name),
            "Stop the instance before removing it"
        );
        self.instance(&name)?;
        let old = self.registry.clone();
        self.registry.instances.retain(|i| i.name != name);
        let previous_level = self.runtime.log_levels.remove(&name);
        if let Err(e) = self.store.remove_instance(&name).await {
            self.registry = old;
            if let Some(level) = previous_level {
                self.runtime.log_levels.insert(name.clone(), level);
            }
            return Err(e);
        }
        self.notify();
        Ok("Instance removed; configuration retained".into())
    }

    async fn execute_start(&mut self, name: String) -> Result<String> {
        self.start(&name).await?;
        Ok("Started".into())
    }

    async fn execute_force_start(&mut self, name: String) -> Result<String> {
        self.start_with_recovery(&name, true).await?;
        Ok("Started after replacing previous session".into())
    }

    async fn execute_stop(&mut self, name: String) -> Result<String> {
        self.stop(&name).await?;
        Ok("Stopped".into())
    }

    async fn execute_update_subscriptions(&mut self, name: String) -> Result<String> {
        anyhow::ensure!(
            self.instance(&name)?.kind == CoreKind::Core,
            "Select a core instance"
        );
        if !self.running.contains_key(&name) {
            return self.diagnostic_plan(&name)?.run_refresh().await;
        }
        astra_ipc::control::request(&self.socket(&name), Command::UpdateSubscriptions).await?;
        Ok("Subscription update scheduled".into())
    }

    async fn execute_reload(&mut self, name: String) -> Result<String> {
        let i = self.instance(&name)?;
        self.reload(&name, &i.config).await?;
        Ok("Configuration hot reloaded; existing sessions retained".into())
    }

    async fn execute_restart(&mut self, name: String) -> Result<String> {
        let i = self.instance(&name)?;
        // Validate before stopping so a bad file never causes downtime.
        self.validate(i.kind, &i.config).await?;
        #[cfg(windows)]
        if self.restart_elevated(&name).await? {
            return Ok("Restarted with current configuration".into());
        }
        self.stop(&name).await?;
        self.start(&name).await?;
        Ok("Restarted with current configuration".into())
    }

    async fn execute_set_config(&mut self, name: String, path: PathBuf) -> Result<String> {
        let i = self.instance(&name)?;
        ensure_config(i.kind, &path)?;
        let path = fs::canonicalize(path)?;
        self.validate(i.kind, &path).await?;
        let index = self
            .registry
            .instances
            .iter()
            .position(|i| i.name == name)
            .unwrap();
        self.registry.instances[index].config = path.clone();
        if let Err(e) = self.store.set_instance_config(&name, path.clone()).await {
            self.registry.instances[index] = i;
            return Err(e);
        }
        if self.running.contains_key(&name) {
            if let Err(error) = self.reload(&name, &path).await {
                let old_path = i.config.clone();
                self.registry.instances[index] = i;
                self.store
                    .set_instance_config(&name, old_path)
                    .await
                    .context("restore previous configuration selection")?;
                return Err(error);
            }
        }
        self.notify();
        Ok("Configuration selected and hot applied when running".into())
    }

    async fn execute_prepare_config(&mut self, name: String) -> Result<String> {
        let i = self.instance(&name)?;
        let created = ensure_config(i.kind, &i.config)?;
        Ok(if created {
            read_config(&i.config)?
        } else {
            String::new()
        })
    }

    async fn execute_clone_config(&mut self, name: String, destination: PathBuf) -> Result<String> {
        let i = self.instance(&name)?;
        // A clone in another directory could silently change relative asset paths.
        let parent = fs::canonicalize(
            destination
                .parent()
                .context("Missing destination directory")?,
        )?;
        let source_parent =
            fs::canonicalize(i.config.parent().context("Missing source directory")?)?;
        anyhow::ensure!(
            parent == source_parent,
            "Clone into the same directory to preserve relative asset paths"
        );
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&destination)?;
        file.write_all(read_config(&i.config)?.as_bytes())?;
        file.sync_all()?;
        if i.kind == CoreKind::Core {
            let src_routing = astra_model::config::routing::routing_path_for(&i.config);
            match fs::symlink_metadata(&src_routing) {
                Ok(_) => {
                    let dst_routing = astra_model::config::routing::routing_path_for(&destination);
                    let mut routing_file = OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .mode(0o600)
                        .open(&dst_routing)?;
                    routing_file.write_all(read_config(&src_routing)?.as_bytes())?;
                    routing_file.sync_all()?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok("Configuration copied; use c to select it".into())
    }

    async fn execute_validate(&mut self, name: String) -> Result<String> {
        let i = self.instance(&name)?;
        self.validate(i.kind, &i.config).await?;
        Ok("Configuration valid".into())
    }

    fn read_logs(&self, name: &str) -> Result<String> {
        self.instance(name)?;
        let path = astra_platform::log_sessions::current(&self.home, name)
            .context("No log yet; start this instance first")?;
        let mut file = fs::File::open(path).context("No log yet; start this instance first")?;
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(24 * 1024)))?;
        let mut bytes = vec![];
        file.take(24 * 1024).read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn execute_shutdown(&mut self) -> Result<String> {
        self.stop_all().await?;
        Ok("Manager and all instances stopped".into())
    }
}

impl Manager {
    fn details(&self, instance: &SupervisedInstance) -> InstanceDetails {
        fn preview(value: &str, limit: usize) -> String {
            let mut text: String = value.chars().take(limit).collect();
            if value.chars().count() > limit {
                text.push('…');
            }
            text
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let elevation_supported = instance.kind == CoreKind::Core
            && elevation::supported()
            && self
                .running
                .get(&instance.name)
                .is_none_or(|run| !matches!(&run.child, ManagedChild::Adopted(_)));
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let elevation_supported = false;
        let mut details = InstanceDetails {
            network_recovery: match astra_platform::recovery::read(
                &self.socket(&instance.name).with_extension("recovery.json"),
            ) {
                Ok(notice) => notice,
                Err(error) => Some(astra_model::recovery::Notice {
                    state: astra_model::recovery::RecoveryState::Pending,
                    timestamp_ms: 0,
                    message: format!("Recovery status could not be read: {error}"),
                    journal: self.socket(&instance.name).with_extension("recovery.json"),
                    boot_id: String::new(),
                }),
            },
            node_tags_supported: true,
            subscription_nodes_supported: true,
            diagnostics_supported: true,
            runtime_supported: true,
            elevation_supported,
            explanation_supported: true,
            log_level: self.level(&instance.name),
            ..InstanceDetails::default()
        };
        let Ok(config) = read_config(&instance.config)
            .and_then(|text| Ok(toml::from_str::<toml::Value>(&text)?))
        else {
            details.config_unavailable = true;
            return details;
        };
        details.auto_start = config_auto_start(&config);
        let standalone = config
            .get("standalone")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        details
            .modes
            .push(if standalone { "Standalone" } else { "Rules" }.into());
        if !standalone {
            let routing_path = astra_model::config::routing::routing_path_for(&instance.config);
            if let Ok(routing) = read_config(&routing_path)
                .and_then(|text| Ok(toml::from_str::<toml::Value>(&text)?))
            {
                details.rules = routing
                    .get("rules")
                    .and_then(toml::Value::as_array)
                    .map_or(0, Vec::len);
            }
        }
        for (key, label) in [
            ("socks5_listen", "SOCKS5"),
            ("http_listen", "HTTP"),
            ("mixed_listen", "Mixed"),
        ] {
            if let Some(address) = config.get(key).and_then(toml::Value::as_str) {
                details
                    .listeners
                    .push(format!("{label} {}", preview(address, 128)));
            }
        }
        for (key, mode) in [("tproxy", "TPROXY"), ("redirect", "REDIRECT")] {
            if config.get(key).is_some() {
                details.modes.push(mode.into());
            }
        }
        if let Some(outbounds) = config.get("outbounds").and_then(toml::Value::as_array) {
            details.outbound_count = outbounds.len();
            details.outbounds = outbounds
                .iter()
                .filter_map(|outbound| {
                    outbound
                        .get("tag")
                        .and_then(toml::Value::as_str)
                        .map(|tag| preview(tag, 96))
                })
                .take(4)
                .collect();
        }
        if let Some(groups) = config.get("proxy_groups").and_then(toml::Value::as_table) {
            details.outbound_count += groups.len();
            details
                .outbounds
                .extend(groups.iter().take(4).map(|(name, group)| {
                    let mode = group
                        .get("mode")
                        .and_then(toml::Value::as_str)
                        .unwrap_or("select");
                    format!("{} [{}]", preview(name, 64), mode)
                }));
        }
        if !config
            .get("proxy_groups")
            .and_then(toml::Value::as_table)
            .is_some_and(|g| g.contains_key("PROXY"))
        {
            details.outbound_count += 1;
            details.outbounds.push("PROXY [select]".into());
        }
        details
    }
}

pub(crate) use server::InstanceSupervisor;
pub(crate) async fn start_native(
    home: PathBuf,
    config_home: PathBuf,
    bin: PathBuf,
    runtime_dir: Option<PathBuf>,
    store: crate::database::Database,
) -> Result<(InstanceSupervisor, tokio::task::JoinHandle<Result<()>>)> {
    let mut manager = Manager::load_with_store(home, config_home, bin, runtime_dir, store).await?;
    manager.recover_processes().await?;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let result = server::run(manager, Some(sender)).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        result
    });
    let client = receiver
        .await
        .context("Native actor failed to initialize")?;
    Ok((client, task))
}

#[cfg(test)]
#[path = "test/manager_test.rs"]
mod tests;
