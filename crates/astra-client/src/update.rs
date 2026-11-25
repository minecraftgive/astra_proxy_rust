use crate::protocol::updates::{UpdateIntent, UpdateRequest, UpdateStatus};
use crate::{
    protocol::Action,
    state::{Client, Input, Prompt},
};
use anyhow::Result;
use futures_util::FutureExt;
use std::path::Path;
use std::time::{Duration, Instant};

/// A fresh countdown belongs to one verified target, never to a status refresh.
pub struct LaunchControl {
    pub automatic: bool,
    key: Option<(String, String)>,
    deadline: Option<Instant>,
    requested: bool,
}
impl Default for LaunchControl {
    fn default() -> Self {
        Self {
            automatic: true,
            key: None,
            deadline: None,
            requested: false,
        }
    }
}
impl LaunchControl {
    pub fn pending(&self) -> bool {
        self.key.is_some()
    }
    pub fn identity(&self) -> Option<(String, String)> {
        self.key.clone()
    }
    pub fn clear(&mut self) {
        self.key = None;
        self.deadline = None;
        self.requested = false;
    }
    fn schedule(&mut self, key: (String, String), now: Instant) {
        if self.key.as_ref() != Some(&key) {
            self.key = Some(key);
            self.requested = false;
            self.deadline = self.automatic.then_some(now + Duration::from_secs(30));
        }
    }
    pub fn due(&self, now: Instant) -> bool {
        self.pending() && (self.requested || self.deadline.is_some_and(|deadline| now >= deadline))
    }
    pub fn toggle(&mut self) {
        self.automatic = !self.automatic;
        self.requested = false;
        self.deadline =
            (self.automatic && self.pending()).then(|| Instant::now() + Duration::from_secs(30));
    }
    pub fn label(&self) -> String {
        use crate::i18n::t;
        if self.pending() {
            if self.due(Instant::now()) {
                return t("Ready to launch; waiting for current work to finish").into();
            }
            if let Some(deadline) = self.deadline {
                return crate::tr!(
                    "Launching the new version in {} seconds",
                    deadline.saturating_duration_since(Instant::now()).as_secs() + 1
                );
            }
            return t("New version ready; launch manually").into();
        }
        t(if self.automatic {
            "Auto launch after installation: 30 seconds"
        } else {
            "Launch after installation: manual"
        })
        .into()
    }
}
pub struct View {
    pub status: UpdateStatus,
}
impl View {
    pub fn new(status: UpdateStatus) -> Self {
        Self { status }
    }
    pub fn decode(text: &str) -> Result<Self> {
        let value: serde_json::Value = serde_json::from_str(text)?;
        anyhow::ensure!(
            value
                .get("schema_version")
                .and_then(|version| version.as_u64())
                == Some(1),
            "This manager does not support the update transaction view"
        );
        Ok(Self::new(serde_json::from_value(value)?))
    }
}

/// Observe only this local host's new transactions. Historical completions must
/// not override an intentional launch with --bin-dir, nor cause restart loops.
#[derive(Default)]
pub struct Restart {
    waker: crate::waker::Waker,
    observed: bool,
    attempted: Option<(String, String)>,
    checking: Option<tokio::task::JoinHandle<Result<Option<crate::windows::Context>>>>,
    ready: Option<crate::windows::Context>,
    installation: Option<crate::installation::Completed>,
    installation_key: Option<(String, String)>,
    installation_update: Option<String>,
    launch_checked: bool,
}
impl Restart {
    pub fn with_waker(mut self, waker: crate::waker::Waker) -> Self {
        self.waker = waker;
        self
    }
    pub fn new(resumed: bool) -> Self {
        // A replacement may first observe a newer update completed while it
        // was starting. Resolving its own release is harmless (returns None).
        Self {
            observed: resumed,
            ..Default::default()
        }
    }

    pub fn defer(&mut self, target: crate::windows::Context) {
        self.ready = Some(target);
        self.launch_checked = false;
    }

    /// Shared by GUI and TUI. Validation is asynchronous; launch waits for the
    /// user's choice/countdown and the existing session checkpoint safeguards.
    pub fn poll_client(
        &mut self,
        client: &mut Client,
        context: &crate::windows::Context,
        idle: bool,
    ) -> Result<Option<crate::windows::Context>> {
        if crate::protocol::target().is_some() {
            return Ok(None);
        }
        if let Some(release) =
            (idle && !client.updates.maintenance.active() && !client.updates.maintenance.failed())
                .then(|| client.updates.maintenance.staged.take())
                .flatten()
        {
            let directory = astra_update::ReleaseStore::new(&context.home).release_dir(&release)?;
            let manifest =
                astra_update::verify_installation_directory(&directory, &Default::default())?;
            anyhow::ensure!(manifest.release_id == release, "Staged package changed");
            {
                let target = crate::self_update::resolve_frontend(context, &directory, &manifest)?
                    .unwrap_or_else(|| context.clone());
                // The maintenance command is explicit and bypasses only the
                // online host ABI gate, never complete-package validation.
                return Ok(Some(target));
            }
        }
        if let Some(target) = client.updates.maintenance.poll(context)? {
            client.updates.launch.clear();
            return Ok(idle.then_some(target));
        }
        if client.updates.maintenance.record.as_ref().is_some_and(|r| {
            r.phase == astra_ipc::management::maintenance::Phase::Complete
                && r.new_process.as_ref().is_some_and(|process| {
                    astra_platform::lifecycle::matches_live(process).is_ok_and(|live| live)
                })
                && !client.installation.busy()
                && client
                    .installation
                    .result
                    .as_ref()
                    .is_none_or(|installed| installed.directory == r.target)
                && std::fs::canonicalize(&context.executable)
                    .is_ok_and(|p| p.parent() == Some(r.target.as_path()))
        }) {
            client.installation.activation = Some(crate::installation::Activation::Running);
        } else if client.installation.activation == Some(crate::installation::Activation::Running) {
            client.installation.activation = client
                .installation
                .result
                .as_ref()
                .map(|_| crate::installation::Activation::Waiting);
        }
        if client.updates.maintenance.active() || client.updates.maintenance.failed() {
            client.updates.launch.clear();
            client.message = client.updates.maintenance.label();
            return Ok(None);
        }
        if client.installation.busy() {
            self.ready = None;
            if let Some(task) = self.checking.take() {
                task.abort();
            }
            return Ok(None);
        }
        let operation = client
            .updates
            .status
            .as_ref()
            .and_then(|s| s.operation.as_ref())
            .map(|o| o.request.operation_id.clone());
        if let Some(package) = client.installation.completed.take() {
            self.installation_update = operation.clone();
            self.installation_key = Some((
                format!("installation:{}", package.directory.display()),
                package.release_id.clone(),
            ));
            self.installation = Some(package);
            if let Some(task) = self.checking.take() {
                task.abort();
            }
            self.ready = None;
            self.attempted = None;
            self.observed = true;
            client.updates.launch.clear();
        } else if self.installation.is_some() && operation != self.installation_update {
            self.installation = None;
            self.installation_key = None;
        }
        let result = self.poll_ready(context, false);
        if result.is_err() {
            client.updates.launch.clear();
        }
        result?;
        let key = self
            .installation_key
            .clone()
            .filter(|_| self.installation.is_some());
        if client.updates.launch.key != key {
            client.updates.launch.clear();
        }
        if self.ready.is_some() {
            if let Some(key) = key {
                client.updates.launch.schedule(key, Instant::now());
            }
        }
        if idle && client.updates.launch.due(Instant::now()) && self.ready.is_some() {
            // The payload/selection may have changed during the countdown.
            // Revalidate off the UI thread immediately before checkpointing.
            if !self.launch_checked {
                self.ready = None;
                self.launch_checked = true;
                let context = context.clone();
                let installation = self.installation.clone();
                let waker = self.waker.clone();
                self.checking = Some(tokio::task::spawn_blocking(move || {
                    let result = match installation {
                        Some(package) => {
                            crate::self_update::resolve_installation(&context, &package)
                        }
                        None => Ok(None),
                    };
                    waker.wake();
                    result
                }));
                return Ok(None);
            }
            self.launch_checked = false;
            return Ok(self.ready.take());
        }
        Ok(None)
    }

    pub async fn poll(
        &mut self,
        context: &crate::windows::Context,
        idle: bool,
    ) -> Result<Option<crate::windows::Context>> {
        self.poll_ready(context, idle)
    }

    pub fn poll_ready(
        &mut self,
        context: &crate::windows::Context,
        idle: bool,
    ) -> Result<Option<crate::windows::Context>> {
        if crate::protocol::target().is_some() {
            return Ok(None);
        }
        let key = self
            .installation_key
            .clone()
            .filter(|_| self.installation.is_some());
        if self
            .checking
            .as_ref()
            .is_some_and(|task| task.is_finished())
        {
            self.ready = self
                .checking
                .take()
                .unwrap()
                .now_or_never()
                .expect("finished update check")??;
        }
        if key != self.attempted {
            self.ready = None;
            if self.checking.is_none() && key.is_some() {
                let context = context.clone();
                self.attempted = key.clone();
                self.launch_checked = false;
                let waker = self.waker.clone();
                let installation = self.installation.clone();
                self.checking = Some(tokio::task::spawn_blocking(move || {
                    let result = match installation {
                        Some(package) => {
                            crate::self_update::resolve_installation(&context, &package)
                        }
                        None => Ok(None),
                    };
                    waker.wake();
                    result
                }));
            }
        }
        Ok(if idle && key.is_some() && key == self.attempted {
            self.ready.take()
        } else {
            None
        })
    }
}

#[derive(Clone, Copy)]
pub enum Command {
    MaintenanceStaged,
    CancelMaintenance,
    RetryMaintenance,
    RestorePrevious,
    MaintenanceLog,
    LaunchNow,
    ToggleAutoLaunch,
    Import,
    Status,
}
impl Command {
    pub const ALL: [Self; 9] = [
        Self::MaintenanceStaged,
        Self::CancelMaintenance,
        Self::RetryMaintenance,
        Self::RestorePrevious,
        Self::MaintenanceLog,
        Self::Import,
        Self::Status,
        Self::LaunchNow,
        Self::ToggleAutoLaunch,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::MaintenanceStaged => "Maintenance restart into staged version",
            Self::CancelMaintenance => "Cancel maintenance before shutdown",
            Self::RetryMaintenance => "Retry maintenance with new version",
            Self::RestorePrevious => "Restore previous version manually",
            Self::MaintenanceLog => "Show maintenance log",
            Self::LaunchNow => "Launch new version now",
            Self::ToggleAutoLaunch => "Toggle automatic launch (30 seconds)",
            Self::Import => "Import local update package",
            Self::Status => "Update status",
        }
    }

    pub fn run(self, ui: &mut Client) -> Input {
        match self {
            Self::MaintenanceStaged => {
                if let Some(status) = &ui.updates.status {
                    if !status.capabilities.operation_running {
                        ui.updates.maintenance.staged = status.staged_release_id.clone();
                    }
                }
                return Input::Idle;
            }
            Self::CancelMaintenance => {
                if !ui.updates.maintenance.active()
                    && ui
                        .updates
                        .maintenance
                        .record
                        .as_ref()
                        .is_none_or(|r| r.phase.terminal())
                {
                    ui.updates.maintenance.error = None;
                }
                ui.updates.launch.automatic = false;
                ui.updates.launch.deadline = None;
                ui.updates.launch.requested = false;
                if ui
                    .updates
                    .maintenance
                    .record
                    .as_ref()
                    .map_or(ui.updates.maintenance.active(), |r| r.cancellable())
                {
                    ui.updates.maintenance.cancel = true;
                }
                return Input::Idle;
            }
            Self::RetryMaintenance | Self::RestorePrevious => {
                if ui.updates.maintenance.failed() {
                    ui.updates.maintenance.recovery =
                        Some(if matches!(self, Self::RestorePrevious) {
                            "previous"
                        } else {
                            "retry"
                        });
                }
                return Input::Idle;
            }
            Self::MaintenanceLog => {
                if let Some(record) = &ui.updates.maintenance.record {
                    use std::io::{Read, Seek, SeekFrom};
                    let path =
                        astra_ipc::management::maintenance::directory(&record.config.state_dir)
                            .join("operation.log");
                    let read = (|| -> std::io::Result<String> {
                        let mut file = std::fs::File::open(&path)?;
                        let length = file.metadata()?.len();
                        file.seek(SeekFrom::Start(length.saturating_sub(64 * 1024)))?;
                        let mut bytes = Vec::new();
                        file.take(64 * 1024).read_to_end(&mut bytes)?;
                        Ok(String::from_utf8_lossy(&bytes).into_owned())
                    })();
                    ui.updates.maintenance.log = Some(match read {
                        Ok(text) => format!("{}\n{text}", path.display()),
                        Err(error) => format!("{}: {error}", path.display()),
                    });
                    ui.installation.open = true;
                }
                return Input::Idle;
            }
            Self::LaunchNow => {
                if ui.updates.launch.pending() {
                    ui.updates.launch.requested = true;
                }
                ui.message = ui.updates.launch.label();
                return Input::Idle;
            }
            Self::ToggleAutoLaunch => {
                ui.updates.launch.toggle();
                ui.message = ui.updates.launch.label();
                return Input::Idle;
            }
            _ => {}
        }
        if let Some(reason) = self.unavailable(ui.updates.status.as_ref()) {
            ui.message = reason.into();
            return Input::Idle;
        }
        match self {
            Self::LaunchNow
            | Self::ToggleAutoLaunch
            | Self::RetryMaintenance
            | Self::RestorePrevious
            | Self::MaintenanceLog
            | Self::MaintenanceStaged
            | Self::CancelMaintenance => unreachable!(),
            Self::Import => {
                ui.prompt(Prompt::UpdatePackage);
                Input::Idle
            }
            Self::Status => Input::Run(Action::UpdateStatus, None),
        }
    }
    pub fn unavailable(self, status: Option<&UpdateStatus>) -> Option<&'static str> {
        match self {
            Self::LaunchNow
            | Self::ToggleAutoLaunch
            | Self::RetryMaintenance
            | Self::RestorePrevious
            | Self::MaintenanceLog
            | Self::MaintenanceStaged
            | Self::CancelMaintenance => None,
            Self::Status => None,
            _ if status.is_none() => Some("Read update status first"),
            _ if status.is_some_and(|s| s.capabilities.operation_running) => {
                Some("An update operation is still running")
            }
            _ => None,
        }
    }
}

pub fn package_action(input: &str, directory: &Path) -> Result<Action> {
    anyhow::ensure!(
        !input.trim().is_empty() && !input.contains(['\n', '\r', '\0']),
        crate::i18n::t("Choose one local update package or directory")
    );
    let path = crate::import::path(input, directory).map_err(|_| {
        anyhow::anyhow!(crate::i18n::t(
            "Choose one local update package or directory"
        ))
    })?;
    Ok(Action::UpdateTransaction {
        request: UpdateRequest::new(UpdateIntent::Stage { package: path }),
    })
}

#[cfg(test)]
#[path = "test/update_test.rs"]
mod tests;

impl View {
    pub fn summary(&self) -> Vec<Vec<crate::highlight::Token>> {
        use crate::i18n::t;
        let status = &self.status;
        let clean = |value: String| {
            value
                .chars()
                .filter(|c| !c.is_control())
                .take(2048)
                .collect::<String>()
        };
        let mut lines: Vec<String> = vec![
            t("Update status · staged, running and next-launch versions are separate").to_owned(),
            crate::tr!("Manager host {}", status.host_version),
            clean(crate::tr!(
                "Manager binary: {}",
                status
                    .manager_binary
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| t("Unknown").to_owned())
            )),
            clean(crate::tr!(
                "Future core launch directory: {}",
                status.runtime_directory.display()
            )),
            crate::tr!(
                "Next launch: {}",
                status
                    .next_launch
                    .as_ref()
                    .map(|r| r.release_id.as_str())
                    .unwrap_or(t("Bundled release"))
            ),
            crate::tr!(
                "Staged release: {}",
                status.staged_release_id.as_deref().unwrap_or(t("None"))
            ),
        ];
        if let Some(operation) = &status.operation {
            lines.push(crate::tr!(
                "Operation {} · {}",
                operation.request.operation_id,
                t(operation.phase.label())
            ));
            if let Some(error) = &operation.error {
                lines.push(clean(crate::tr!("Attention: {}", error)));
            }
        }
        lines.push(
            t("Closing this interface does not update hosts. Maintenance restarts end existing sessions.")
                .to_owned(),
        );
        lines
            .into_iter()
            .map(|line| vec![crate::highlight::Token::raw(line)])
            .collect()
    }
}
