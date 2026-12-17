#[cfg(any(target_os = "linux", target_os = "macos"))]
mod elevation;
mod nettool_environment;
mod network;
mod nodes;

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
mod history;
pub(crate) mod import;
mod orchestration;
mod probes;
mod recovery;
mod rules;
mod server;
use anyhow::{bail, Context, Result};
use astra_ipc::control;
use astra_ipc::management::v2::{
    BundleFileWrite, ConfigRevisionInfo, Document, DryRunOutcome, HealthReport, ImportOutcome,
    ImportSource, InboundTakeover, InstanceDetails, LogLevel, ProfileInspection, RuleSpec,
    SaveOutcome, StartOutcome,
};
use astra_model::control::Command;
use astra_platform::platform::set_private;
use astra_platform::platform::DirBuilderExt;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use astra_platform::platform::LocalListener as UnixListener;
#[cfg(all(test, windows))]
use astra_platform::platform::LocalListener as UnixListener;
use astra_platform::platform::OpenOptionsExt;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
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

pub(super) const CORE_BINARY: &str = "astra-core";

pub(super) fn core_binary_path(bin: &Path) -> PathBuf {
    bin.join(astra_platform::platform::executable(CORE_BINARY))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SupervisedInstance {
    pub name: String,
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
    SaveNodes {
        name: String,
        path: Option<PathBuf>,
        original: Option<String>,
        text: String,
    },
    SaveBundle {
        name: String,
        files: Vec<astra_ipc::management::v2::BundleFileWrite>,
    },
    InspectProfile(String),
    Connect {
        name: String,
        takeover: Option<InboundTakeover>,
        force: bool,
    },
    Disconnect(String),
    ActivateProfile {
        name: String,
        force: bool,
    },
    SetAutoStart {
        name: String,
        enabled: bool,
    },
    Import {
        name: String,
        source: ImportSource,
        activate: bool,
    },
    AddRule {
        name: String,
        rule: RuleSpec,
        position: Option<usize>,
    },
    MoveRule {
        name: String,
        from_index: usize,
        to_index: usize,
    },
    UpdateRule {
        name: String,
        index: usize,
        rule: RuleSpec,
    },
    DeleteRule {
        name: String,
        index: usize,
    },
    DryRunSave {
        name: String,
        files: Vec<BundleFileWrite>,
    },
    ConfigHistory(String),
    Rollback {
        name: String,
        revision: u64,
    },
    Health(String),
    ApplyFix {
        name: String,
        fix_id: String,
    },
    Reap,
    Shutdown,
}

impl SupervisorCommand {
    pub(crate) fn description(&self) -> String {
        match self {
            Self::Create { name } => format!("Create {name}"),
            Self::Add(i) => format!("Add {}", i.name),
            Self::Remove(name) => format!("Remove {name}"),
            Self::Start(name) => format!("Start {name}"),
            Self::StartSilent(name) => format!("Start {name}"),
            Self::ForceStart(name) => format!("Force start {name}"),
            Self::Stop(name) => format!("Stop {name}"),
            Self::Restart(name) => format!("Restart {name}"),
            Self::Reload(name) => format!("Reload {name}"),
            Self::Validate(name) => format!("Validate {name}"),
            Self::SetConfig { name, .. } => format!("Set config for {name}"),
            Self::CloneConfig { name, .. } => format!("Clone config for {name}"),
            Self::SetLogLevel { name, level } => {
                format!("Set log level for {name} to {}", level.as_str())
            }
            Self::UpdateSubscriptions(name) => format!("Update subscriptions for {name}"),
            Self::Runtime { name, .. } => format!("Update runtime for {name}"),
            Self::PrepareElevation { name, .. } => format!("Prepare elevation for {name}"),
            Self::CancelElevation { name, .. } => format!("Cancel elevation for {name}"),
            Self::Save { name, .. } => format!("Save configuration for {name}"),
            Self::SaveRouting { name, .. } => format!("Save routing configuration for {name}"),
            Self::SaveNodes { name, .. } => format!("Save nodes configuration for {name}"),
            Self::SaveBundle { name, .. } => format!("Save configuration bundle for {name}"),
            Self::InspectProfile(name) => format!("Inspect profile {name}"),
            Self::Connect { name, .. } => format!("Connect {name}"),
            Self::Disconnect(name) => format!("Disconnect {name}"),
            Self::ActivateProfile { name, .. } => format!("Activate profile {name}"),
            Self::SetAutoStart { name, enabled } => format!("Set auto_start={enabled} for {name}"),
            Self::Import { name, .. } => format!("Import nodes for {name}"),
            Self::AddRule { name, .. } => format!("Add routing rule for {name}"),
            Self::MoveRule { name, .. } => format!("Move routing rule for {name}"),
            Self::UpdateRule { name, .. } => format!("Update routing rule for {name}"),
            Self::DeleteRule { name, .. } => format!("Delete routing rule for {name}"),
            Self::DryRunSave { name, .. } => format!("Dry-run save for {name}"),
            Self::ConfigHistory(name) => format!("Read config history for {name}"),
            Self::Rollback { name, revision } => format!("Rollback {name} to r{revision}"),
            Self::Health(name) => format!("Health check for {name}"),
            Self::ApplyFix { name, fix_id } => format!("Apply fix {fix_id} for {name}"),
            Self::Reap => "Reap exited cores".into(),
            Self::Shutdown => "Shutdown manager".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum SupervisorResult {
    Done(String),
    Start(StartOutcome),
    Runtime(astra_model::runtime::Snapshot),
    Save(SaveOutcome),
    ElevationOffer(serde_json::Value),
    ProfileInspection(ProfileInspection),
    Import(ImportOutcome),
    DryRun(DryRunOutcome),
    ConfigHistory(Vec<ConfigRevisionInfo>),
    Health(HealthReport),
}

#[derive(Debug)]
struct StaleSessionError(anyhow::Error);
impl std::fmt::Display for StaleSessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}
impl std::error::Error for StaleSessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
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
static NEXT_RUNNING_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(super) fn next_running_generation() -> u64 {
    NEXT_RUNNING_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FileStamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
    #[cfg(unix)]
    ino: u64,
}

pub(super) fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
        #[cfg(unix)]
        ino,
    })
}

pub(super) struct Running {
    child: ManagedChild,
    config: String,
    routing_config: Option<String>,
    node_files: Vec<astra_model::control::ConfigFileSnapshot>,
    config_path: PathBuf,
    boot_id: Option<String>,
    generation: u64,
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
    publisher: Option<std::sync::Arc<server::Hub>>,
    state: crate::registry::Registry,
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
                return Err(anyhow::Error::new(StaleSessionError(
                    anyhow::Error::new(error).context(format!(
                        "Control endpoint could not be safely recovered: {}; it may be active or inaccessible; the marker was retained. Use Force start to replace the previous session",
                        socket.display()
                    )),
                )));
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
    diagnostic_executable: PathBuf,
    config_path: PathBuf,
    text: String,
    routing_text: Option<String>,
    node_files: Option<Vec<astra_model::control::ConfigFileSnapshot>>,
    running: bool,
    control: Option<(PathBuf, Option<u32>)>,
}
#[derive(Serialize)]
struct DiagnoseRequestPayload {
    config: String,
    targets: Option<Vec<String>>,
    list_targets: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    node_files: Option<Vec<astra_model::control::ConfigFileSnapshot>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    routing_text: Option<String>,
}
#[derive(Serialize)]
struct StdinConfigPayload {
    config: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    node_files: Option<Vec<astra_model::control::ConfigFileSnapshot>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    routing_text: Option<String>,
}
pub(super) fn default_diagnostic_executable(bin: &std::path::Path) -> Result<PathBuf> {
    #[cfg(test)]
    {
        let candidate = bin.join(astra_platform::platform::executable(
            "astra-diagnostic-fixture",
        ));
        if candidate.exists() {
            return Ok(candidate);
        }
    }
    #[cfg(not(test))]
    let _ = bin;
    std::env::current_exe().context("locate current executable")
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
            for file in &snapshot.node_files {
                anyhow::ensure!(
                    file.text.len() <= astra_model::config::NODES_DOCUMENT_LIMIT,
                    "Node configuration exceeds 2 MiB"
                );
            }
            self.config_path = snapshot.path;
            self.text = snapshot.text;
            self.routing_text = snapshot.routing_text;
            self.node_files = Some(snapshot.node_files);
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
        let payload = serde_json::to_vec(&DiagnoseRequestPayload {
            config: self.text,
            targets: Some(targets),
            list_targets: false,
            node_files: self.node_files,
            routing_text: self.routing_text,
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
                for file in &snapshot.node_files {
                    anyhow::ensure!(
                        file.text.len() <= astra_model::config::NODES_DOCUMENT_LIMIT,
                        "Node configuration exceeds 2 MiB"
                    );
                }
                self.config_path = snapshot.path;
                self.text = snapshot.text;
                self.routing_text = snapshot.routing_text;
                self.node_files = Some(snapshot.node_files);
            }
            let selected = targets.is_some() || list;
            let payload = if selected {
                serde_json::to_vec(&DiagnoseRequestPayload {
                    config: self.text,
                    targets,
                    list_targets: list,
                    node_files: self.node_files,
                    routing_text: self.routing_text,
                })?
            } else if self.node_files.is_some() || self.routing_text.is_some() {
                serde_json::to_vec(&StdinConfigPayload {
                    config: self.text,
                    node_files: self.node_files,
                    routing_text: self.routing_text,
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
            let output = match timeout(Duration::from_secs(90), collect(&mut child, payload)).await
            {
                Ok(result) => result?,
                Err(_) => {
                    let _ = network::terminate(&mut child).await;
                    anyhow::bail!("Diagnostic core timed out");
                }
            };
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

fn read_effective_config(path: &Path) -> Result<String> {
    let text = read_config(path)?;
    if let std::borrow::Cow::Owned(converted) =
        astra_platform::config_migration::core_for_host(&text)?.0
    {
        return Ok(converted);
    }
    Ok(text)
}

fn config_auto_start(runtime_dir: &Path, path: &Path, config: &toml::Value) -> Result<bool> {
    let legacy = config
        .get("auto_start")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    astra_platform::instance_settings::auto_start(
        runtime_dir,
        path,
        astra_platform::instance_settings::InstanceKind::Client,
        legacy,
    )
}

fn validation_warnings(output: &std::process::Output) -> String {
    let mut warnings = String::new();
    for line in String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter(|s| s.starts_with("WARN "))
    {
        warnings.push('\n');
        warnings.push_str(line);
    }
    if !warnings.is_empty() {
        astra_ipc::progress::report("Configuration warning", warnings.trim());
    }
    warnings
}

pub(crate) fn read_config_auto_start(runtime_dir: &Path, path: &Path) -> Result<bool> {
    let config: toml::Value = toml::from_str(&read_effective_config(path)?)?;
    config_auto_start(runtime_dir, path, &config)
}

pub(crate) fn read_config_outbound_hint(path: &Path) -> Option<String> {
    let effective = read_effective_config(path).ok()?;
    let groups = nodes::collect_proxy_groups_best_effort(path, &effective, None);
    if groups.contains_key("PROXY") {
        return Some("PROXY".into());
    }
    if let Some((first_group, _)) = groups.iter().next() {
        return Some(first_group.clone());
    }
    nodes::collect_outbound_tags_best_effort(path, &effective, None)
        .into_iter()
        .next()
}

/// Only NotFound creates a template; permission errors and existing files are preserved.
fn ensure_config(path: &Path) -> Result<bool> {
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
    let template = astra_model::config::template();
    if let Err(error) = file
        .write_all(template.as_bytes())
        .and_then(|()| file.sync_all())
    {
        let _ = fs::remove_file(path);
        return Err(error).context("Write default configuration");
    }
    let nodes_existed = astra_model::config::nodes::nodes_path_for(path).exists();
    let nodes_path = match nodes::ensure_nodes_config(path) {
        Ok(nodes_path) => nodes_path,
        Err(error) => {
            let _ = fs::remove_file(path);
            return Err(error);
        }
    };
    if let Err(error) = ensure_routing_config(path) {
        let _ = fs::remove_file(path);
        if !nodes_existed {
            let _ = fs::remove_file(nodes_path);
        }
        return Err(error);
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
    let template = match read_config(core_path) {
        Ok(core_text) => {
            let effective = astra_platform::config_migration::core_for_host(&core_text)?.0;
            let has_external_nodes = nodes::core_has_external_nodes(core_path, &effective);
            astra_model::config::routing_template_for_bundle(&effective, has_external_nodes)
        }
        Err(_) => astra_model::config::routing_template(),
    };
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
    let config: astra_model::config::proxy::ProxyConfig =
        toml::from_str(&astra_platform::config_migration::core_for_host(core_text)?.0)?;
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
    let node_files = nodes::collect_node_snapshots_strict(core_path, core_text)?;
    Ok(control::bundle_config_digest(
        core_text,
        &node_files,
        routing.as_deref(),
    ))
}

pub(crate) fn best_effort_digest_for_core(core_path: &Path, core_text: &str) -> u64 {
    let routing = read_routing_text_if_needed(core_path, core_text)
        .ok()
        .flatten();
    let node_files = nodes::collect_node_snapshots_best_effort(core_path, core_text);
    control::bundle_config_digest(core_text, &node_files, routing.as_deref())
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
    let Ok(routing_text) = read_routing_text_if_needed(&instance.config, &core_text) else {
        return true;
    };
    let Ok(node_files) = nodes::collect_node_snapshots_strict(&instance.config, &core_text) else {
        return true;
    };
    if let Some(applied) = applied {
        let canonical =
            fs::canonicalize(&instance.config).unwrap_or_else(|_| instance.config.clone());
        let digest = control::bundle_config_digest(&core_text, &node_files, routing_text.as_deref());
        applied.path != canonical || applied.digest != digest
    } else {
        core_text != running.config
            || routing_text != running.routing_config
            || node_files != running.node_files
    }
}

impl Manager {
    fn notify(&self) {
        if let Some(publisher) = &self.publisher {
            publisher.publish(self);
        }
    }
    #[cfg(test)]
    fn node_tags(&self, name: &str) -> Result<Vec<String>> {
        self.node_tags_with_snapshot(name, None)
    }
    pub(super) fn node_sources(
        &self,
        name: &str,
    ) -> Result<Vec<astra_ipc::management::v2::NodeSourceInfo>> {
        let instance = self.instance(name)?;
        nodes::migrate_legacy_subscriptions_if_needed(
            &instance.config,
            &self.home,
            &self.config_home,
            &self.runtime_dir,
            Some(name),
        )?;
        nodes::node_sources_for(&instance.config, &self.config_home)
    }
    pub(super) fn nodes_document(
        &self,
        name: &str,
        path: Option<PathBuf>,
    ) -> Result<astra_ipc::management::v2::NodesDocument> {
        let instance = self.instance(name)?;
        let core_effective = read_effective_config(&instance.config)?;
        let allowed = nodes::node_files_entries(&core_effective);
        let (target_path, _kind, writable) = nodes::resolve_instance_node_path(
            &instance.config,
            &self.config_home,
            path.as_deref(),
            &allowed,
        )?;
        let (exists, text) = match nodes::read_nodes_if_exists(&target_path)? {
            Some(text) => (true, text),
            None => (false, String::new()),
        };
        let revision = crate::registry::revision(&text);
        Ok(astra_ipc::management::v2::NodesDocument {
            instance: self.state.identity(name)?,
            path: target_path,
            exists,
            writable,
            text,
            revision,
        })
    }
    fn node_tags_with_snapshot(
        &self,
        name: &str,
        snapshot: Option<&astra_model::control::ConfigSnapshot>,
    ) -> Result<Vec<String>> {
        let instance = self.instance(name)?;
        let mut tags = std::collections::BTreeSet::new();
        let (core_path, effective_text, snapshots) = match snapshot {
            Some(snap) => {
                let Ok((migrated, _)) = astra_platform::config_migration::core_for_host(&snap.text)
                else {
                    return Ok(Vec::new());
                };
                (
                    snap.path.as_path(),
                    migrated.into_owned(),
                    Some(snap.node_files.as_slice()),
                )
            }
            None => {
                let Ok(text) = read_effective_config(&instance.config) else {
                    return Ok(Vec::new());
                };
                (instance.config.as_path(), text, None)
            }
        };
        if let Ok(_config) = toml::from_str::<toml::Value>(&effective_text) {
            tags.extend(nodes::collect_outbound_tags_best_effort(
                core_path,
                &effective_text,
                snapshots,
            ));
            tags.extend(
                nodes::collect_proxy_groups_best_effort(core_path, &effective_text, snapshots)
                    .into_keys(),
            );
            tags.insert("PROXY".into());
        }
        Ok(tags.into_iter().collect())
    }
    fn diagnostic_plan(&self, name: &str) -> Result<DiagnosticPlan> {
        let instance = self.instance(name)?;
        let running = self.running.get(name);
        Ok(DiagnosticPlan {
            runtime_dir: self.runtime_dir.clone(),
            log_path: self.log(name)?,
            executable: core_binary_path(&self.bin),
            diagnostic_executable: default_diagnostic_executable(&self.bin)?,
            config_path: running
                .map(|r| r.config_path.clone())
                .unwrap_or_else(|| instance.config.clone()),
            text: match running {
                Some(r) => r.config.clone(),
                None => read_config(&instance.config)?,
            },
            routing_text: running.and_then(|r| r.routing_config.clone()),
            node_files: running.map(|r| r.node_files.clone()),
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
        let state = crate::registry::Registry::open(&home, 2048)?;
        Self::load_with_registry(home, config_home, bin, runtime_dir, state)
    }
    fn load_with_registry(
        home: PathBuf,
        config_home: PathBuf,
        bin: PathBuf,
        runtime_dir: Option<PathBuf>,
        state: crate::registry::Registry,
    ) -> Result<Self> {
        let runtime_dir = runtime_dir.map_or_else(astra_platform::storage::runtime_root, Ok)?;
        private_dir(&runtime_dir)?;
        let runtime_dir = fs::canonicalize(runtime_dir)?;
        private_dir(&config_home)?;
        private_dir(&config_home.join("configs"))?;
        // Manager state opened without legacy registry migration.
        let stored = state.instances()?;
        let mut instances = Vec::new();
        let mut log_levels = HashMap::new();
        for item in stored {
            validate_name(&item.name)?;
            instances.push(SupervisedInstance {
                name: item.name.clone(),
                config: item.config,
            });
            log_levels.insert(item.name, item.log_level);
        }
        anyhow::ensure!(instances.len() <= 64, "Maximum 64 instances");
        let registry = Registry { instances };
        let runtime = RuntimeState { log_levels };
        Ok(Self {
            publisher: None,
            state,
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
        self.state.add_instance(crate::registry::StoredInstance {
            name: instance.name.clone(),
            config: instance.config.clone(),
            log_level: self.level(&instance.name),
            inbound_takeover: Default::default(),
        })?;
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
    fn reap(&mut self) -> Result<bool> {
        let mut exited = vec![];
        for (name, run) in &mut self.running {
            if let Some(status) = run.child.try_wait()? {
                exited.push((name.clone(), status));
            }
        }
        let reaped = !exited.is_empty();
        for (name, status) in exited {
            self.running.remove(&name);
            self.forget_process(&name)?;
            self.exits.insert(name.clone(), format!("Exited: {status}"));
            // This socket belongs to the child we just reaped, never to an arbitrary PID.
            let _ = astra_platform::platform::recover_stale_endpoint(&self.socket(&name));
        }
        Ok(reaped)
    }
    async fn validate(&self, path: &Path) -> Result<String> {
        self.validate_text(path, &read_config(path)?).await
    }
    async fn validate_text(&self, path: &Path, text: &str) -> Result<String> {
        astra_ipc::progress::report("Validate configuration", path.display().to_string());
        use tokio::io::AsyncWriteExt;
        let output = timeout(Duration::from_secs(20), async {
            let mut child = core_process(core_binary_path(&self.bin), &self.runtime_dir)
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
        Ok(validation_warnings(&output))
    }
    async fn validate_routing_text(&self, core_path: &Path, text: &str) -> Result<String> {
        astra_ipc::progress::report(
            "Validate routing configuration",
            core_path.display().to_string(),
        );
        use tokio::io::AsyncWriteExt;
        let output = timeout(Duration::from_secs(20), async {
            let mut child = core_process(core_binary_path(&self.bin), &self.runtime_dir)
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
        Ok(validation_warnings(&output))
    }
    async fn validate_nodes_text_cli(
        &self,
        core_path: &Path,
        node_file: Option<&Path>,
        text: &str,
    ) -> Result<String> {
        astra_ipc::progress::report(
            "Validate nodes configuration",
            node_file.unwrap_or(core_path).display().to_string(),
        );
        use tokio::io::AsyncWriteExt;
        let output = timeout(Duration::from_secs(20), async {
            let mut command = core_process(core_binary_path(&self.bin), &self.runtime_dir);
            command.arg("--check-nodes-stdin").arg(core_path);
            if let Some(node_file) = node_file {
                command.arg("--node-file").arg(node_file);
            }
            let mut child = command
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
                .context("Nodes configuration check failed")
        })
        .await
        .context("Nodes configuration check timed out")??;
        anyhow::ensure!(
            output.status.success(),
            "Nodes configuration invalid:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(validation_warnings(&output))
    }
    async fn validate_bundle_cli(
        &self,
        core_path: &Path,
        core: Option<&str>,
        routing: Option<&str>,
        nodes: &[(PathBuf, Option<&str>)],
    ) -> Result<String> {
        #[derive(Serialize)]
        struct Node<'a> {
            path: &'a Path,
            text: Option<&'a str>,
        }
        #[derive(Serialize)]
        struct Bundle<'a> {
            core: Option<&'a str>,
            routing: Option<&'a str>,
            nodes: Vec<Node<'a>>,
        }
        astra_ipc::progress::report(
            "Validate configuration bundle",
            core_path.display().to_string(),
        );
        let payload = serde_json::to_vec(&Bundle {
            core,
            routing,
            nodes: nodes
                .iter()
                .map(|(path, text)| Node {
                    path: path.as_path(),
                    text: *text,
                })
                .collect(),
        })?;
        use tokio::io::AsyncWriteExt;
        let output = timeout(Duration::from_secs(20), async {
            let mut child = core_process(core_binary_path(&self.bin), &self.runtime_dir)
                .arg("--check-bundle-stdin")
                .arg(core_path)
                .env_remove("ASTRA_CONTROL_SOCKET")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()?;
            let mut stdin = child.stdin.take().context("Missing validation input")?;
            stdin.write_all(&payload).await?;
            drop(stdin);
            child
                .wait_with_output()
                .await
                .context("Bundle configuration check failed")
        })
        .await
        .context("Bundle configuration check timed out")??;
        anyhow::ensure!(
            output.status.success(),
            "Configuration bundle invalid:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(validation_warnings(&output))
    }
    fn validate_in_memory(&self, path: &Path) -> Result<String> {
        let raw = read_config(path)?;
        let (validation_text, warning) = astra_platform::config_migration::core_for_host(&raw)?;
        let result = nodes::validate_merged_bundle_in_memory(path, &validation_text, None);
        if let Err(error) = result {
            return Err(match warning {
                Some(warning) => error.context(format!("WARN {warning}")),
                None => error,
            });
        }
        let warnings = match warning {
            Some(warning) => {
                let line = format!("WARN {warning}");
                astra_ipc::progress::report("Configuration warning", &line);
                format!("\n{line}")
            }
            None => String::new(),
        };
        Ok(warnings)
    }
    async fn start(&mut self, name: &str) -> Result<String> {
        self.start_with_recovery(name, false).await
    }
    async fn start_with_recovery(&mut self, name: &str, force: bool) -> Result<String> {
        self.start_with_policy(name, force, true).await
    }
    async fn start_with_policy(
        &mut self,
        name: &str,
        force: bool,
        allow_uac: bool,
    ) -> Result<String> {
        self.start_with_policy_opts(name, force, allow_uac, false)
            .await
    }
    async fn start_with_policy_opts(
        &mut self,
        name: &str,
        force: bool,
        allow_uac: bool,
        skip_validate: bool,
    ) -> Result<String> {
        self.reap()?;
        if let Some(running) = self.running.get(name) {
            let status = control::request(&self.socket(name), Command::Status)
                .await
                .with_context(|| format!("Instance is unavailable: {name}"))?;
            anyhow::ensure!(
                Some(status.pid) == running.child.id(),
                "Core PID mismatch: {name}"
            );
            return Ok(String::new());
        }
        let instance = if force {
            self.registered_instance(name)?
        } else {
            self.instance(name)?
        };
        // Recheck at spawn as well so silent starts can never reach UAC.
        anyhow::ensure!(
            allow_uac || !self.needs_elevation(&instance)? || Self::elevation_service_installed()?,
            "Silent startup requires manual action: {name} needs administrator permission for TUN; register the Windows privilege service or start it in the TUI"
        );
        nodes::migrate_legacy_subscriptions_if_needed(
            &instance.config,
            &self.home,
            &self.config_home,
            &self.runtime_dir,
            Some(name),
        )?;
        let warnings = if skip_validate {
            String::new()
        } else {
            self.validate_in_memory(&instance.config)?
        };
        astra_ipc::progress::counted("Start instance", name.to_owned(), 0, 1);
        self.start_with_options(name, None, force, allow_uac)
            .await?;
        astra_ipc::progress::counted("Instance ready", name.to_owned(), 1, 1);
        Ok(warnings)
    }
    fn needs_elevation(&self, instance: &SupervisedInstance) -> Result<bool> {
        #[cfg(windows)]
        return Ok(
            astra_platform::runtime::load_overrides_in(&self.runtime_dir, &instance.config)?
                .tun
                == Some(true)
                && !astra_platform::elevation::is_elevated()?,
        );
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
        let exe = core_binary_path(&self.bin);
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
            "Silent startup requires manual action: {name} needs administrator permission for TUN; register the Windows privilege service or start it in the TUI"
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
                core_process(core_binary_path(&self.bin), &self.runtime_dir)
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
        let routing_config = read_routing_text_if_needed(&instance.config, &config)
            .ok()
            .flatten();
        let node_files = nodes::collect_node_snapshots_best_effort(&instance.config, &config);
        self.running.insert(
            name.to_owned(),
            Running {
                child,
                config,
                routing_config,
                node_files,
                config_path: instance.config.clone(),
                boot_id: None,
                generation: next_running_generation(),
            },
        );
        self.exits.remove(name);
        self.notify();
        let ready_started = tokio::time::Instant::now();
        let mut last_progress = tokio::time::Instant::now() - Duration::from_secs(1);
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(if elevate { 30 } else { 10 });
        let mut poll_ms = 2u64;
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
            if let Ok(identity) = control::identity(&socket).await {
                anyhow::ensure!(
                    Some(identity.process.pid) == run.child.id(),
                    "Core PID mismatch"
                );
                if let Err(error) = self.commit_process_with_identity(name, identity).await {
                    let cleanup = self.stop(name).await;
                    return Err(error).context(format!(
                        "Core readiness could not be committed; candidate cleanup: {cleanup:?}"
                    ));
                }
                self.notify();
                return Ok(());
            }
            sleep(Duration::from_millis(poll_ms)).await;
            poll_ms = (poll_ms * 2).min(15);
        }
        self.stop(name).await?;
        bail!("Core did not become ready:\n{}", self.tail(name, 2048))
    }
    async fn reload(&mut self, name: &str, path: &Path) -> Result<()> {
        self.reload_with_options(name, path, false).await
    }
    async fn reload_with_options(
        &mut self,
        name: &str,
        path: &Path,
        skip_validate: bool,
    ) -> Result<()> {
        astra_ipc::progress::report("Reload core", name.to_owned());
        self.instance(name)?;
        if !skip_validate {
            self.validate(path).await?;
        }
        let status = control::request(
            &self.socket(name),
            Command::Reload {
                path: Some(path.to_owned()),
            },
        )
        .await?;
        let core_text = read_config(path)?;
        let routing_config = read_routing_text_if_needed(path, &core_text).ok().flatten();
        let node_files = nodes::collect_node_snapshots_best_effort(path, &core_text);
        let run = self
            .running
            .get_mut(name)
            .context("Instance is not running")?;
        anyhow::ensure!(run.child.id() == Some(status.pid), "Core PID mismatch");
        run.config = core_text;
        run.routing_config = routing_config;
        run.node_files = node_files;
        run.generation = next_running_generation();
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
        system_proxy: Option<bool>,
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
        if let Some(enabled) = system_proxy {
            next.system_proxy = Some(enabled);
        }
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
        if astra_platform::runtime::load_overrides_in(&self.runtime_dir, &instance.config)?.tun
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
            .filter(|i| self.running.contains_key(&i.name))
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
        self.check_name(&i.name)?;
        ensure_config(&i.config)?;
        i.config = fs::canonicalize(&i.config)?;
        self.validate(&i.config).await?;
        let stored = crate::registry::StoredInstance {
            name: i.name.clone(),
            config: i.config.clone(),
            log_level: self.level(&i.name),
            inbound_takeover: Default::default(),
        };
        self.registry.instances.push(i);
        if let Err(e) = self.state.add_instance(stored) {
            self.registry.instances.pop();
            return Err(e);
        }
        self.notify();
        Ok("Instance added".into())
    }
    async fn create(&mut self, name: String) -> Result<String> {
        self.check_name(&name)?;
        let directory = self.config_home.join("configs");
        private_dir(&directory)?;
        let config = directory.join(format!("{name}.toml"));
        ensure_config(&config)?;
        self.add(SupervisedInstance { name, config }).await
    }
    async fn save_typed(
        &mut self,
        name: String,
        original: String,
        text: String,
    ) -> Result<astra_ipc::management::v2::SaveOutcome> {
        anyhow::ensure!(
            text.len() <= CONFIG_LIMIT,
            crate::error::message(
                astra_ipc::management::v2::ErrorCode::InvalidRequest,
                "Configuration exceeds 480 KiB"
            )
        );
        let instance = self.instance(&name)?;
        anyhow::ensure!(
            read_config(&instance.config)? == original,
            crate::error::message(
                astra_ipc::management::v2::ErrorCode::Conflict,
                "Conflict: file changed on disk; reopen before editing"
            )
        );
        let text = astra_platform::config_migration::core(&text)?;
        anyhow::ensure!(text.len() <= CONFIG_LIMIT, "Configuration exceeds 480 KiB");
        let (validation_text, warning) =
            astra_platform::config_migration::core_for_host(&text)?;
        let validation_result =
            nodes::validate_merged_bundle_in_memory(&instance.config, &validation_text, None);
        if let Err(error) = validation_result {
            return Err(match warning {
                Some(warning) => error.context(format!("WARN {warning}")),
                None => error,
            });
        }
        let warnings = self.validate_text(&instance.config, &text).await?;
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
        history::record_snapshot(
            &self.home,
            &name,
            &instance.config,
            "SaveConfig",
            &[(astra_ipc::management::v2::FileScope::Config, instance.config.clone())],
        )?;
        let backups = self.home.join("backups");
        private_dir(&backups)?;
        atomic_write(
            &backups.join(format!("{name}.toml.bak")),
            original.as_bytes(),
        )?;
        atomic_write(&instance.config, text.as_bytes())?;
        let mut outcome = self
            .reload_or_rollback(&name, &instance.config, &instance.config, Some(&original))
            .await?;
        outcome.message.push_str(&warnings);
        let _ = self.state.emit_event(
            None,
            "health_changed",
            &format!("Configuration saved for {name}"),
            Some(astra_ipc::management::v2::EventPayload::HealthChanged {
                instance: name.clone(),
            }),
        );
        Ok(outcome)
    }
    async fn save_routing(
        &mut self,
        name: String,
        original: String,
        text: String,
    ) -> Result<astra_ipc::management::v2::SaveOutcome> {
        anyhow::ensure!(
            text.len() <= CONFIG_LIMIT,
            crate::error::message(
                astra_ipc::management::v2::ErrorCode::InvalidRequest,
                "Configuration exceeds 480 KiB"
            )
        );
        let instance = self.instance(&name)?;
        let routing_path = astra_model::config::routing::routing_path_for(&instance.config);
        anyhow::ensure!(
            read_config(&routing_path)? == original,
            crate::error::message(
                astra_ipc::management::v2::ErrorCode::Conflict,
                "Conflict: file changed on disk; reopen before editing"
            )
        );
        astra_model::config::validate_routing_text(&text)?;
        let warnings = self.validate_routing_text(&instance.config, &text).await?;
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
        history::record_snapshot(
            &self.home,
            &name,
            &instance.config,
            "SaveRouting",
            &[(astra_ipc::management::v2::FileScope::Routing, routing_path.clone())],
        )?;
        let backups = self.home.join("backups");
        private_dir(&backups)?;
        atomic_write(
            &backups.join(format!("{name}.routing.toml.bak")),
            original.as_bytes(),
        )?;
        atomic_write(&routing_path, text.as_bytes())?;
        let mut outcome = self
            .reload_or_rollback(&name, &instance.config, &routing_path, Some(&original))
            .await?;
        outcome.message.push_str(&warnings);
        let _ = self.state.emit_event(
            None,
            "health_changed",
            &format!("Routing configuration saved for {name}"),
            Some(astra_ipc::management::v2::EventPayload::HealthChanged {
                instance: name.clone(),
            }),
        );
        Ok(outcome)
    }
    async fn save_nodes(
        &mut self,
        name: String,
        path: Option<PathBuf>,
        original: Option<String>,
        text: String,
    ) -> Result<astra_ipc::management::v2::SaveOutcome> {
        use astra_ipc::management::v2::{ErrorCode, FileScope, NodeSourceKind};
        anyhow::ensure!(
            text.len() <= astra_model::config::NODES_DOCUMENT_LIMIT,
            crate::error::message(
                ErrorCode::InvalidRequest,
                "Nodes configuration exceeds 2 MiB"
            )
        );
        let instance = self.instance(&name)?;
        let core_effective = read_effective_config(&instance.config)?;
        let allowed = nodes::node_files_entries(&core_effective);
        let (target_path, kind, writable) = nodes::resolve_instance_node_path(
            &instance.config,
            &self.config_home,
            path.as_deref(),
            &allowed,
        )?;
        anyhow::ensure!(
            writable,
            crate::error::message(
                ErrorCode::InvalidRequest,
                format!("Node file {} is not writable", target_path.display())
            )
        );
        Self::verify_original_state(&target_path, original.as_deref(), nodes::read_nodes_text, "on disk")?;
        astra_model::config::nodes::validate_nodes_text(&text)
            .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, err))?;
        let snapshots = nodes::overlay_bundle_node_snapshots(
            &instance.config,
            &core_effective,
            &[(target_path.clone(), text.clone())],
        )?;
        nodes::validate_merged_bundle_in_memory(&instance.config, &core_effective, Some(&snapshots))
            .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, format!("{err:#}")))?;
        let cli_node_file = matches!(kind, NodeSourceKind::External).then_some(target_path.as_path());
        let warnings = self
            .validate_nodes_text_cli(&instance.config, cli_node_file, &text)
            .await?;
        Self::verify_original_state(&target_path, original.as_deref(), nodes::read_nodes_text, "during validation")?;
        astra_ipc::progress::report(
            "Save nodes configuration",
            "Validation passed; writing private backup and atomic replacement",
        );
        history::record_snapshot(
            &self.home,
            &name,
            &instance.config,
            "SaveNodes",
            &[(FileScope::Nodes, target_path.clone())],
        )?;
        let companion = nodes::canonicalize_or_normalize(&astra_model::config::nodes::nodes_path_for(
            &fs::canonicalize(&instance.config)?,
        ))?;
        if let Some(prev) = &original {
            let backups = self.home.join("backups");
            private_dir(&backups)?;
            let backup_path =
                nodes::backup_path_for(&backups, &name, FileScope::Nodes, &target_path, &companion);
            atomic_write(&backup_path, prev.as_bytes())?;
        }
        if let Some(parent) = target_path.parent() {
            private_dir(parent)?;
        }
        atomic_write(&target_path, text.as_bytes())?;
        let mut outcome = self
            .reload_or_rollback(&name, &instance.config, &target_path, original.as_deref())
            .await?;
        outcome.message.push_str(&warnings);
        let _ = self.state.emit_event(
            None,
            "health_changed",
            &format!("Nodes configuration saved for {name}"),
            Some(astra_ipc::management::v2::EventPayload::HealthChanged {
                instance: name.clone(),
            }),
        );
        Ok(outcome)
    }
    async fn save_bundle(
        &mut self,
        name: String,
        files: Vec<astra_ipc::management::v2::BundleFileWrite>,
    ) -> Result<astra_ipc::management::v2::SaveOutcome> {
        use astra_ipc::management::v2::{ErrorCode, FileScope, SaveState};
        anyhow::ensure!(
            !files.is_empty(),
            crate::error::message(
                ErrorCode::InvalidRequest,
                "Bundle save requires at least one file"
            )
        );
        let instance = self.instance(&name)?;
        let (canonical_core, core_dir, canonical_config_home) =
            nodes::canonical_config_dirs(&instance.config, &self.config_home)?;
        let disk_core_effective = read_effective_config(&canonical_core)?;
        let candidate_core_raw = files
            .iter()
            .filter(|f| f.scope == FileScope::Config)
            .map(|f| f.text.as_str())
            .collect::<Vec<_>>();
        anyhow::ensure!(
            candidate_core_raw.len() <= 1,
            crate::error::message(
                ErrorCode::InvalidRequest,
                "Duplicate Config target in bundle"
            )
        );
        let candidate_core_migrated = if let Some(raw) = candidate_core_raw.first() {
            anyhow::ensure!(
                raw.len() <= CONFIG_LIMIT,
                crate::error::message(ErrorCode::InvalidRequest, "Configuration exceeds 480 KiB")
            );
            let migrated = astra_platform::config_migration::core(raw)?.into_owned();
            anyhow::ensure!(
                migrated.len() <= CONFIG_LIMIT,
                crate::error::message(ErrorCode::InvalidRequest, "Configuration exceeds 480 KiB")
            );
            Some(migrated)
        } else {
            None
        };
        let candidate_core_effective = if let Some(migrated) = &candidate_core_migrated {
            let (validation_text, warning) =
                astra_platform::config_migration::core_for_host(migrated)?;
            let local_validation = toml::from_str::<astra_model::config::proxy::ProxyConfig>(&validation_text)
                .context("invalid TOML configuration")
                .and_then(|cfg| cfg.validate_local());
            if let Err(error) = local_validation {
                return Err(match warning {
                    Some(warning) => error.context(format!("WARN {warning}")),
                    None => error,
                });
            }
            Some(validation_text.into_owned())
        } else {
            None
        };
        let allowed_node_entries = nodes::collect_declared_node_files_union(
            &disk_core_effective,
            candidate_core_effective.as_deref(),
        );
        let canonical_routing = nodes::resolve_safe_node_target(
            &astra_model::config::routing::routing_path_for(&canonical_core),
            &core_dir,
            &canonical_config_home,
        )?;
        let companion = nodes::canonicalize_or_normalize(
            &astra_model::config::nodes::nodes_path_for(&canonical_core),
        )?;

        struct PreparedWrite {
            scope: FileScope,
            path: PathBuf,
            original: Option<String>,
            write_text: String,
        }
        let mut prepared = Vec::with_capacity(files.len());
        let mut seen_paths = std::collections::HashSet::new();
        for entry in files {
            let (target_path, write_text) = match entry.scope {
                FileScope::Config => {
                    if let Some(p) = &entry.path {
                        let resolved = nodes::resolve_safe_node_target(
                            p,
                            &core_dir,
                            &canonical_config_home,
                        )?;
                        anyhow::ensure!(
                            resolved == canonical_core,
                            crate::error::message(
                                ErrorCode::InvalidRequest,
                                format!("Config path {} does not match instance config", p.display())
                            )
                        );
                    }
                    let migrated = candidate_core_migrated
                        .clone()
                        .expect("candidate core present");
                    (canonical_core.clone(), migrated)
                }
                FileScope::Routing => {
                    anyhow::ensure!(
                        entry.text.len() <= CONFIG_LIMIT,
                        crate::error::message(
                            ErrorCode::InvalidRequest,
                            "Configuration exceeds 480 KiB"
                        )
                    );
                    if let Some(p) = &entry.path {
                        let resolved = nodes::resolve_safe_node_target(
                            p,
                            &core_dir,
                            &canonical_config_home,
                        )?;
                        anyhow::ensure!(
                            resolved == canonical_routing,
                            crate::error::message(
                                ErrorCode::InvalidRequest,
                                format!(
                                    "Routing path {} does not match instance routing config",
                                    p.display()
                                )
                            )
                        );
                    }
                    astra_model::config::validate_routing_text(&entry.text)
                        .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, err.to_string()))?;
                    (canonical_routing.clone(), entry.text)
                }
                FileScope::Nodes => {
                    anyhow::ensure!(
                        entry.text.len() <= astra_model::config::NODES_DOCUMENT_LIMIT,
                        crate::error::message(
                            ErrorCode::InvalidRequest,
                            "Nodes configuration exceeds 2 MiB"
                        )
                    );
                    let (target, _kind, writable) = nodes::resolve_instance_node_path(
                        &canonical_core,
                        &self.config_home,
                        entry.path.as_deref(),
                        &allowed_node_entries,
                    )?;
                    anyhow::ensure!(
                        writable,
                        crate::error::message(
                            ErrorCode::InvalidRequest,
                            format!("Node file {} is not writable", target.display())
                        )
                    );
                    astra_model::config::nodes::validate_nodes_text(&entry.text)
                        .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, err))?;
                    (target, entry.text)
                }
            };
            anyhow::ensure!(
                seen_paths.insert(target_path.clone()),
                crate::error::message(
                    ErrorCode::InvalidRequest,
                    format!("Duplicate target file in bundle: {}", target_path.display())
                )
            );
            prepared.push(PreparedWrite {
                scope: entry.scope,
                path: target_path,
                original: entry.original,
                write_text,
            });
        }

        let verify_all = |label: &str| -> Result<()> {
            for item in &prepared {
                match item.scope {
                    FileScope::Nodes => Self::verify_original_state(
                        &item.path,
                        item.original.as_deref(),
                        nodes::read_nodes_text,
                        label,
                    )?,
                    FileScope::Config | FileScope::Routing => Self::verify_original_state(
                        &item.path,
                        item.original.as_deref(),
                        read_config,
                        label,
                    )?,
                }
            }
            Ok(())
        };

        verify_all("on disk")?;

        let merged_core_effective = candidate_core_effective
            .as_deref()
            .unwrap_or(disk_core_effective.as_str());
        let node_overrides: Vec<(PathBuf, String)> = prepared
            .iter()
            .filter(|item| item.scope == FileScope::Nodes)
            .map(|item| (item.path.clone(), item.write_text.clone()))
            .collect();
        let bundle_snapshots = nodes::overlay_bundle_node_snapshots(
            &canonical_core,
            merged_core_effective,
            &node_overrides,
        )?;
        nodes::validate_merged_bundle_in_memory(
            &canonical_core,
            merged_core_effective,
            Some(&bundle_snapshots),
        )
        .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, format!("{err:#}")))?;

        let core_arg = prepared
            .iter()
            .find(|item| item.scope == FileScope::Config)
            .map(|item| item.write_text.as_str());
        let routing_arg = prepared
            .iter()
            .find(|item| item.scope == FileScope::Routing)
            .map(|item| item.write_text.as_str());
        let nodes_arg: Vec<(PathBuf, Option<&str>)> = prepared
            .iter()
            .filter(|item| item.scope == FileScope::Nodes)
            .map(|item| (item.path.clone(), Some(item.write_text.as_str())))
            .collect();
        let warnings = self
            .validate_bundle_cli(&canonical_core, core_arg, routing_arg, &nodes_arg)
            .await?;

        verify_all("during validation")?;

        astra_ipc::progress::report(
            "Save configuration bundle",
            "Validation passed; writing private backups and atomic replacements",
        );
        let snapshot_targets: Vec<(FileScope, PathBuf)> = prepared
            .iter()
            .map(|item| (item.scope, item.path.clone()))
            .collect();
        history::record_snapshot(
            &self.home,
            &name,
            &canonical_core,
            "SaveBundle",
            &snapshot_targets,
        )?;
        let backups = self.home.join("backups");
        private_dir(&backups)?;
        for item in &prepared {
            if let Some(prev) = &item.original {
                let backup_path =
                    nodes::backup_path_for(&backups, &name, item.scope, &item.path, &companion);
                atomic_write(&backup_path, prev.as_bytes())?;
            }
        }

        let rollback_targets: Vec<(PathBuf, Option<String>)> = prepared
            .iter()
            .map(|item| (item.path.clone(), item.original.clone()))
            .collect();
        let mut written_indices = Vec::with_capacity(prepared.len());
        for (idx, item) in prepared.iter().enumerate() {
            if let Some(parent) = item.path.parent() {
                if let Err(error) = private_dir(parent) {
                    let _ = Self::restore_written_slice(&rollback_targets, &written_indices);
                    return Err(error.into());
                }
            }
            if let Err(error) = atomic_write(&item.path, item.write_text.as_bytes()) {
                let _ = Self::restore_written_slice(&rollback_targets, &written_indices);
                return Err(error.into());
            }
            written_indices.push(idx);
        }

        let running = self.running.contains_key(&name);
        if running {
            if let Err(error) = self.reload_with_options(&name, &canonical_core, true).await {
                if let Err(restore) = Self::restore_written_slice(&rollback_targets, &written_indices) {
                    return Err(crate::save::failed(
                        SaveState::RecoveryFailed,
                        None,
                        None,
                        format!(
                            "Reload failed: {error:#}; source restoration failed: {restore:#}. Backup retained"
                        ),
                    ));
                }
                if let Err(restore) = self.reload_with_options(&name, &canonical_core, true).await {
                    return Err(crate::save::failed(
                        SaveState::OutcomeUnknown,
                        Some(false),
                        None,
                        format!(
                            "Reload failed: {error:#}; original files restored, but runtime restoration could not be confirmed: {restore:#}. Backup retained"
                        ),
                    ));
                }
                let mut failure = crate::save::outcome(
                    SaveState::Restored,
                    Some(false),
                    Some(false),
                    format!("Reload failed: {error:#}; original files and runtime restored"),
                );
                failure.recovery = Some("Previous sources and runtime confirmed".into());
                return Err(crate::save::SaveFailure {
                    outcome: failure,
                    source: None,
                }
                .into());
            }
        }
        self.notify();
        let _ = self.state.emit_event(
            None,
            "health_changed",
            &format!("Configuration bundle saved for {name}"),
            Some(astra_ipc::management::v2::EventPayload::HealthChanged {
                instance: name.clone(),
            }),
        );
        let mut message = if !running {
            "Validated and saved; instance stopped; configuration applies on next start. Previous files: state directory backups/".to_owned()
        } else {
            "Validated and saved; new connections use the reloaded configuration. Previous files: state directory backups/".to_owned()
        };
        message.push_str(&warnings);
        Ok(crate::save::outcome(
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
    fn restore_written_slice(targets: &[(PathBuf, Option<String>)], indices: &[usize]) -> Result<()> {
        for &idx in indices.iter().rev() {
            let (path, original) = &targets[idx];
            match original {
                Some(prev) => atomic_write(path, prev.as_bytes())?,
                None => match fs::remove_file(path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                },
            }
        }
        Ok(())
    }
    fn verify_original_state(
        path: &Path,
        original: Option<&str>,
        reader: fn(&Path) -> Result<String>,
        phase: &str,
    ) -> Result<()> {
        use astra_ipc::management::v2::ErrorCode;
        match original {
            None => match fs::symlink_metadata(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Ok(_) => Err(crate::error::message(
                    ErrorCode::Conflict,
                    format!(
                        "Conflict: file {} already exists {phase}; reopen before editing",
                        path.display()
                    ),
                )),
                Err(error) => Err(error.into()),
            },
            Some(expected) => match reader(path) {
                Ok(current) if current == expected => Ok(()),
                Ok(_) => Err(crate::error::message(
                    ErrorCode::Conflict,
                    format!("Conflict: file changed {phase}; reopen before editing"),
                )),
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
                {
                    Err(crate::error::message(
                        ErrorCode::Conflict,
                        format!("Conflict: file removed {phase}; reopen before editing"),
                    ))
                }
                Err(error) => Err(error),
            },
        }
    }
    async fn reload_or_rollback(
        &mut self,
        name: &str,
        core_path: &Path,
        write_path: &Path,
        original: Option<&str>,
    ) -> Result<astra_ipc::management::v2::SaveOutcome> {
        use crate::save::{failed, outcome};
        use astra_ipc::management::v2::SaveState;
        let running = self.running.contains_key(name);
        if running {
            if let Err(error) = self.reload_with_options(name, core_path, true).await {
                let restore_result = match original {
                    Some(prev) => atomic_write(write_path, prev.as_bytes()),
                    None => match fs::remove_file(write_path) {
                        Ok(()) => Ok(()),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(e) => Err(e.into()),
                    },
                };
                if let Err(restore) = restore_result {
                    return Err(failed(SaveState::RecoveryFailed,None,None,format!("Reload failed: {error:#}; source restoration failed: {restore:#}. Backup retained")));
                }
                if let Err(restore) = self.reload_with_options(name, core_path, true).await {
                    return Err(failed(SaveState::OutcomeUnknown,Some(false),None,format!("Reload failed: {error:#}; original file restored, but runtime restoration could not be confirmed: {restore:#}. Backup retained")));
                }
                let mut failure = outcome(
                    SaveState::Restored,
                    Some(false),
                    Some(false),
                    format!("Reload failed: {error:#}; original file and runtime restored"),
                );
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
            SupervisorCommand::Reap => Ok(SupervisorResult::Done(String::new())),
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
            SupervisorCommand::Create { name } => {
                Ok(SupervisorResult::Done(self.create(name).await?))
            }
            SupervisorCommand::SetLogLevel { name, level } => Ok(SupervisorResult::Done(
                self.execute_set_log_level(name, level).await?,
            )),
            SupervisorCommand::Remove(name) => {
                Ok(SupervisorResult::Done(self.execute_remove(name).await?))
            }
            SupervisorCommand::Start(name) => {
                Ok(SupervisorResult::Start(self.execute_start(name).await?))
            }
            SupervisorCommand::StartSilent(name) => {
                let warnings = self.start_with_policy(&name, false, false).await?;
                Ok(SupervisorResult::Done(format!("Started{warnings}")))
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
            SupervisorCommand::SaveNodes {
                name,
                path,
                original,
                text,
            } => Ok(SupervisorResult::Save(
                self.save_nodes(name, path, original, text).await?,
            )),
            SupervisorCommand::SaveBundle { name, files } => Ok(SupervisorResult::Save(
                self.save_bundle(name, files).await?,
            )),
            SupervisorCommand::CloneConfig { name, destination } => Ok(SupervisorResult::Done(
                self.execute_clone_config(name, destination).await?,
            )),
            SupervisorCommand::Validate(name) => {
                Ok(SupervisorResult::Done(self.execute_validate(name).await?))
            }
            SupervisorCommand::InspectProfile(name) => {
                Ok(SupervisorResult::ProfileInspection(self.inspect_profile(&name)?))
            }
            SupervisorCommand::Connect {
                name,
                takeover,
                force,
            } => Ok(SupervisorResult::Start(
                self.connect_profile(&name, takeover, force).await?,
            )),
            SupervisorCommand::Disconnect(name) => {
                Ok(SupervisorResult::Done(self.disconnect_profile(&name).await?))
            }
            SupervisorCommand::ActivateProfile { name, force } => {
                Ok(SupervisorResult::Start(self.activate_profile(&name, force).await?))
            }
            SupervisorCommand::SetAutoStart { name, enabled } => Ok(SupervisorResult::Done(
                self.set_auto_start(&name, enabled).await?,
            )),
            SupervisorCommand::Import {
                name,
                source,
                activate,
            } => Ok(SupervisorResult::Import(
                self.import_nodes(name, source, activate).await?,
            )),
            SupervisorCommand::AddRule {
                name,
                rule,
                position,
            } => Ok(SupervisorResult::Save(
                self.mutate_rule(&name, rules::RuleOp::Add { rule, position })
                    .await?,
            )),
            SupervisorCommand::MoveRule {
                name,
                from_index,
                to_index,
            } => Ok(SupervisorResult::Save(
                self.mutate_rule(
                    &name,
                    rules::RuleOp::Move {
                        from_index,
                        to_index,
                    },
                )
                .await?,
            )),
            SupervisorCommand::UpdateRule { name, index, rule } => Ok(SupervisorResult::Save(
                self.mutate_rule(&name, rules::RuleOp::Update { index, rule })
                    .await?,
            )),
            SupervisorCommand::DeleteRule { name, index } => Ok(SupervisorResult::Save(
                self.mutate_rule(&name, rules::RuleOp::Delete { index })
                    .await?,
            )),
            SupervisorCommand::DryRunSave { name, files } => {
                Ok(SupervisorResult::DryRun(self.dry_run_save(&name, files)?))
            }
            SupervisorCommand::ConfigHistory(name) => {
                Ok(SupervisorResult::ConfigHistory(self.config_history(&name)?))
            }
            SupervisorCommand::Rollback { name, revision } => {
                Ok(SupervisorResult::Save(self.rollback(&name, revision).await?))
            }
            SupervisorCommand::Health(name) => {
                Ok(SupervisorResult::Health(self.health_report(&name).await?))
            }
            SupervisorCommand::ApplyFix { name, fix_id } => {
                Ok(SupervisorResult::Save(self.apply_fix(&name, &fix_id).await?))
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
        self.instance(&name)?;
        let running = self.running.get(&name).context("Instance is not running")?;
        let expected = running.child.id();
        anyhow::ensure!(
            expected_pid.is_none() || expected_pid == expected,
            "Core PID changed; refresh before changing runtime state"
        );
        #[cfg(windows)]
        let (enables_tun, system_proxy) = match &command {
            astra_model::runtime::Command::Tun(true) => (true, None),
            astra_model::runtime::Command::SetModes {
                system_proxy,
                tun: Some(true),
            } => (true, *system_proxy),
            _ => (false, None),
        };
        #[cfg(windows)]
        if enables_tun
            && allow_uac
            && matches!(running.child, ManagedChild::Normal(_))
            && !astra_platform::elevation::is_elevated()?
        {
            return self
                .elevate_runtime_tun(&name, allow_uac, system_proxy)
                .await;
        }
        let response = control::runtime(&self.socket(&name), command.clone()).await;
        #[cfg(windows)]
        if enables_tun
            && response
                .as_ref()
                .is_err_and(|error| error.to_string().contains("administrator permission"))
        {
            return self
                .elevate_runtime_tun(&name, allow_uac, system_proxy)
                .await;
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
        if let Err(error) = self.state.set_instance_log_level(&name, level) {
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
        if let Err(e) = self.state.remove_instance(&name) {
            self.registry = old;
            if let Some(level) = previous_level {
                self.runtime.log_levels.insert(name.clone(), level);
            }
            return Err(e);
        }
        self.notify();
        Ok("Instance removed; configuration retained".into())
    }

    async fn execute_start(&mut self, name: String) -> Result<StartOutcome> {
        let instance = self.registered_instance(&name)?;
        if self.running.contains_key(&name) {
            self.start(&name).await?;
            return Ok(StartOutcome::Started {
                message: "Started".into(),
            });
        }
        if let Some(reason) = self.blocked.get(&name) {
            return Ok(StartOutcome::StaleSession {
                message: format!(
                    "Instance {name} awaits identity verification: {reason}; its process and record were retained. Use Force start to replace the previous session"
                ),
            });
        }
        if ensure_config(&instance.config)? {
            let path = fs::canonicalize(&instance.config)?;
            let text = read_config(&path)?;
            let revision = crate::registry::revision(&text);
            return Ok(StartOutcome::ConfigRegenerated(Document {
                instance: self.state.identity(&name)?,
                path,
                text,
                revision,
            }));
        }
        match self.start(&name).await {
            Ok(warnings) => Ok(StartOutcome::Started {
                message: format!("Started{warnings}"),
            }),
            Err(error) if error.chain().any(|cause| cause.is::<StaleSessionError>()) => {
                Ok(StartOutcome::StaleSession {
                    message: format!("{error:#}"),
                })
            }
            Err(error) => Err(error),
        }
    }

    async fn execute_force_start(&mut self, name: String) -> Result<String> {
        let warnings = self.start_with_recovery(&name, true).await?;
        Ok(format!(
            "Started after replacing previous session{warnings}"
        ))
    }

    async fn execute_stop(&mut self, name: String) -> Result<String> {
        self.stop(&name).await?;
        Ok("Stopped".into())
    }

    async fn execute_update_subscriptions(&mut self, name: String) -> Result<String> {
        let instance = self.instance(&name)?;
        let migrated = nodes::migrate_legacy_subscriptions_if_needed(
            &instance.config,
            &self.home,
            &self.config_home,
            &self.runtime_dir,
            Some(&name),
        )?;
        if !self.running.contains_key(&name) {
            return self.diagnostic_plan(&name)?.run_refresh().await;
        }
        let running_had_legacy = self.running.get(&name).is_some_and(|run| {
            toml::from_str::<toml::Value>(&run.config)
                .ok()
                .is_some_and(|val| val.get("subscriptions").is_some() || val.get("subscription").is_some())
        });
        if migrated || running_had_legacy {
            self.reload(&name, &instance.config).await?;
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
        let warnings = self.validate_in_memory(&i.config)?;
        #[cfg(windows)]
        if self.restart_elevated(&name).await? {
            return Ok(format!("Restarted with current configuration{warnings}"));
        }
        self.stop(&name).await?;
        self.start_with_policy_opts(&name, false, true, true).await?;
        Ok(format!("Restarted with current configuration{warnings}"))
    }

    async fn execute_set_config(&mut self, name: String, path: PathBuf) -> Result<String> {
        let i = self.instance(&name)?;
        ensure_config(&path)?;
        let path = fs::canonicalize(path)?;
        let warnings = self.validate(&path).await?;
        let index = self
            .registry
            .instances
            .iter()
            .position(|i| i.name == name)
            .unwrap();
        self.registry.instances[index].config = path.clone();
        if let Err(e) = self.state.set_instance_config(&name, path.clone()) {
            self.registry.instances[index] = i;
            return Err(e);
        }
        if self.running.contains_key(&name) {
            if let Err(error) = self.reload_with_options(&name, &path, true).await {
                let old_path = i.config.clone();
                self.registry.instances[index] = i;
                self.state
                    .set_instance_config(&name, old_path)
                    .context("restore previous configuration selection")?;
                return Err(error);
            }
        }
        self.notify();
        Ok(format!(
            "Configuration selected and hot applied when running{warnings}"
        ))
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
        let core_bytes = read_config(&i.config)?;
        let (routing_bytes, nodes_bytes) = {
            let src_routing = astra_model::config::routing::routing_path_for(&i.config);
            let routing = match fs::symlink_metadata(&src_routing) {
                Ok(_) => Some(read_config(&src_routing)?),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            let src_nodes = astra_model::config::nodes::nodes_path_for(&i.config);
            let nodes = nodes::read_nodes_if_exists(&src_nodes)?;
            (routing, nodes)
        };
        let mut created: Vec<PathBuf> = Vec::new();
        let write_clone = |dst: &Path, data: &[u8], created: &mut Vec<PathBuf>| -> Result<()> {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(dst)?;
            created.push(dst.to_path_buf());
            file.write_all(data)?;
            file.sync_all()?;
            Ok(())
        };
        let result = (|| -> Result<()> {
            write_clone(&destination, core_bytes.as_bytes(), &mut created)?;
            if let Some(routing) = routing_bytes {
                let dst_routing = astra_model::config::routing::routing_path_for(&destination);
                write_clone(&dst_routing, routing.as_bytes(), &mut created)?;
            }
            if let Some(nodes) = nodes_bytes {
                let dst_nodes = astra_model::config::nodes::nodes_path_for(&destination);
                write_clone(&dst_nodes, nodes.as_bytes(), &mut created)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            for path in created {
                let _ = fs::remove_file(path);
            }
            return Err(error);
        }
        Ok("Configuration copied; use c to select it".into())
    }

    async fn execute_validate(&mut self, name: String) -> Result<String> {
        let i = self.instance(&name)?;
        let warnings = self.validate(&i.config).await?;
        Ok(format!("Configuration valid{warnings}"))
    }

    #[cfg(test)]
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

fn self_routed_from_value(config: &toml::Value) -> bool {
    let has_standard_inbound = [
        "socks5_listen",
        "http_listen",
        "mixed_listen",
        "tun",
        "tproxy",
        "redirect",
    ]
    .iter()
    .any(|key| config.get(*key).is_some());
    if has_standard_inbound {
        return false;
    }
    let (dns_listener, dns_rules) = match config.get("dns").and_then(toml::Value::as_table) {
        Some(dns) => {
            let enable = dns
                .get("enable")
                .and_then(toml::Value::as_bool)
                .unwrap_or(true);
            let listen = match dns.get("listen") {
                None => true,
                Some(toml::Value::String(s)) => !s.is_empty(),
                Some(toml::Value::Array(a)) => !a.is_empty(),
                _ => false,
            };
            let respect_rules = dns
                .get("respect_rules")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false);
            (enable && listen, enable && respect_rules)
        }
        None => (false, false),
    };
    let has_process_bindings = config
        .get("process_bindings")
        .and_then(toml::Value::as_table)
        .is_some_and(|t| !t.is_empty());
    !dns_rules && (dns_listener || has_process_bindings)
}

impl Manager {
    pub(super) fn refresh_dynamic_details(
        &self,
        instance: &SupervisedInstance,
        details: &mut InstanceDetails,
    ) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let elevation_supported = elevation::supported()
            && self
                .running
                .get(&instance.name)
                .is_none_or(|run| !matches!(&run.child, ManagedChild::Adopted(_)));
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let elevation_supported = false;
        details.elevation_supported = elevation_supported;
        details.log_level = self.level(&instance.name);
        details.inbound_takeover = self
            .state
            .instance(&instance.name)
            .ok()
            .map(|s| s.inbound_takeover);
        details.control_socket = Some(self.socket(&instance.name));
        details.boot_id = self
            .running
            .get(&instance.name)
            .and_then(|run| run.boot_id.clone());
    }

    #[cfg(test)]
    fn details(&self, instance: &SupervisedInstance) -> InstanceDetails {
        self.details_with_node_paths(instance).0
    }

    pub(super) fn details_with_node_paths(
        &self,
        instance: &SupervisedInstance,
    ) -> (InstanceDetails, Vec<PathBuf>) {
        fn preview(value: &str, limit: usize) -> String {
            let mut text: String = value.chars().take(limit).collect();
            if value.chars().count() > limit {
                text.push('…');
            }
            text
        }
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
            explanation_supported: true,
            ..InstanceDetails::default()
        };
        self.refresh_dynamic_details(instance, &mut details);
        let mut node_paths = vec![astra_model::config::nodes::nodes_path_for(&instance.config)];
        let running = self.running.get(&instance.name);
        let (config_text, node_snapshots) = match running {
            Some(run) if run.config_path == instance.config => {
                let migrated = astra_platform::config_migration::core_for_host(&run.config)
                    .map(|(cow, _)| cow.into_owned())
                    .ok();
                match migrated {
                    Some(text) => (text, Some(run.node_files.as_slice())),
                    None => {
                        details.config_unavailable = true;
                        return (details, node_paths);
                    }
                }
            }
            _ => {
                let Ok(text) = read_effective_config(&instance.config) else {
                    details.config_unavailable = true;
                    return (details, node_paths);
                };
                (text, None)
            }
        };
        let Ok(config) = toml::from_str::<toml::Value>(&config_text) else {
            details.config_unavailable = true;
            return (details, node_paths);
        };
        if let Some(entries) = config.get("node_files").and_then(toml::Value::as_array) {
            let core_dir = instance
                .config
                .parent()
                .unwrap_or_else(|| Path::new("."));
            for entry in entries.iter().filter_map(toml::Value::as_str) {
                let resolved = astra_model::config::resolve(core_dir, entry);
                if !node_paths.contains(&resolved) {
                    node_paths.push(resolved);
                }
            }
        }
        match config_auto_start(&self.runtime_dir, &instance.config, &config) {
            Ok(auto_start) => details.auto_start = auto_start,
            Err(_) => {
                details.config_unavailable = true;
                details.auto_start = false;
            }
        }
        let self_routed = self_routed_from_value(&config);
        details
            .modes
            .push(if self_routed { "Self-routed" } else { "Rules" }.into());
        if !self_routed {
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
        {
            let outbound_tags = nodes::collect_outbound_tags_best_effort(
                &instance.config,
                &config_text,
                node_snapshots,
            );
            details.outbound_count = outbound_tags.len();
            details.outbounds = outbound_tags
                .into_iter()
                .take(4)
                .map(|tag| preview(&tag, 96))
                .collect();
            let merged_groups = nodes::collect_proxy_groups_best_effort(
                &instance.config,
                &config_text,
                node_snapshots,
            );
            details.outbound_count += merged_groups.len();
            details
                .outbounds
                .extend(merged_groups.iter().take(4).map(|(name, group)| {
                    let mode = match group.mode {
                        astra_model::groups::Mode::Select => "select",
                        astra_model::groups::Mode::Auto => "url-test",
                        astra_model::groups::Mode::Fallback => "fallback",
                        astra_model::groups::Mode::LoadBalance => "load-balance",
                        astra_model::groups::Mode::Relay => "relay",
                    };
                    format!("{} [{}]", preview(name, 64), mode)
                }));
            if !merged_groups.contains_key("PROXY") {
                details.outbound_count += 1;
                details.outbounds.push("PROXY [select]".into());
            }
        }
        (details, node_paths)
    }
}

pub(crate) use server::InstanceSupervisor;
pub(crate) async fn start_native(
    home: PathBuf,
    config_home: PathBuf,
    bin: PathBuf,
    runtime_dir: Option<PathBuf>,
    state: crate::registry::Registry,
) -> Result<(InstanceSupervisor, tokio::task::JoinHandle<Result<()>>)> {
    let mut manager = Manager::load_with_registry(home, config_home, bin, runtime_dir, state)?;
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
