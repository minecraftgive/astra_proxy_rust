//! Shared preference metadata, persistence, startup and terminal selection.
pub use crate::client::preferences::*;
pub mod program_info;
#[cfg(windows)]
use crate::client::startup as startup_registration;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use crate::client::startup_unix as startup_registration;
use crate::client::{i18n::t, state::Client, tr};
use anyhow::{Context, Result};
use futures_util::FutureExt;
use std::path::PathBuf;

/// Frontends consume these effects with their own rendering and input systems.
pub struct PreferenceEffects {
    pub palette: Option<(Accent, ColorDepth)>,
    pub motion: Option<MotionMode>,
    pub mouse: Option<bool>,
}
pub fn effects(previous: Option<&Preferences>, p: &Preferences) -> PreferenceEffects {
    PreferenceEffects {
        palette: previous
            .is_none_or(|old| old.accent != p.accent || old.colors != p.colors)
            .then_some((p.accent, p.colors)),
        motion: previous
            .is_none_or(|old| old.motion != p.motion)
            .then_some(p.motion),
        mouse: (previous.is_some_and(|old| old.mouse != p.mouse)
            || (previous.is_none() && !p.mouse))
            .then_some(p.mouse),
    }
}

pub const UNIX_SOCKET_MAX_BYTES: usize = 104;

/// 5 global settings categories for `,:设置 (Settings)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsCategory {
    ProxyBypassAndTun,
    SilentAutoStart,
    LanguageThemeAndLayout,
    ExternalEditor,
    StorageAndAuditTrail,
}

pub const SETTINGS_CATEGORIES: [SettingsCategory; 5] = [
    SettingsCategory::ProxyBypassAndTun,
    SettingsCategory::SilentAutoStart,
    SettingsCategory::LanguageThemeAndLayout,
    SettingsCategory::ExternalEditor,
    SettingsCategory::StorageAndAuditTrail,
];

impl SettingsCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::ProxyBypassAndTun => "1. 系统代理绕过与 TUN 服务",
            Self::SilentAutoStart => "2. 开机静默自启 (免提权弹窗)",
            Self::LanguageThemeAndLayout => "3. 语言、主题与响应式断点",
            Self::ExternalEditor => "4. 外部编辑器",
            Self::StorageAndAuditTrail => "5. 存储目录与历史操作记录",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditEntry {
    pub operation_id: String,
    pub action: String,
    pub status: String,
    pub ok: bool,
    pub timestamp_ms: u64,
}

/// Checks Unix socket path byte length against the 104-byte sun_path limit.
pub fn socket_path_byte_check(path: &std::path::Path) -> (usize, usize, bool) {
    let bytes = path.as_os_str().len();
    (bytes, UNIX_SOCKET_MAX_BYTES, bytes <= UNIX_SOCKET_MAX_BYTES)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Language,
    Accent,
    Colors,
    Motion,
    Mouse,
    StartPage,
    ExitIp,
    ExitLatency,
    ExitInterval,
    ExitKeepAlive,
    Terminal,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    StartupRegistration,
    #[cfg(any(windows, target_os = "macos"))]
    SilentStartup,
    #[cfg(windows)]
    WindowsService,
}
pub const ALL_FIELDS: &[Field] = &[
    Field::Language,
    Field::Accent,
    Field::Colors,
    Field::Motion,
    Field::Mouse,
    Field::StartPage,
    Field::ExitIp,
    Field::ExitLatency,
    Field::ExitInterval,
    Field::ExitKeepAlive,
    Field::Terminal,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    Field::StartupRegistration,
    #[cfg(any(windows, target_os = "macos"))]
    Field::SilentStartup,
    #[cfg(windows)]
    Field::WindowsService,
];
pub const SECTIONS: [(&str, std::ops::Range<usize>); 4] = [
    ("Appearance", 0..4),
    ("Interaction", 4..6),
    ("Exit probe", 6..10),
    ("Startup", 10..ALL_FIELDS.len()),
];

impl Field {
    pub fn label(self) -> &'static str {
        match self {
            Self::Language => "Language",
            Self::Accent => "Accent color",
            Self::Colors => "Colors",
            Self::Motion => "Motion",
            Self::Mouse => "Mouse",
            Self::StartPage => "Start page",
            Self::ExitIp => "Exit IP",
            Self::ExitLatency => "Exit TCP latency",
            Self::ExitInterval => "Latency interval",
            Self::ExitKeepAlive => "Keep probe process",
            Self::Terminal => "Terminal",
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            Self::StartupRegistration => {
                if cfg!(target_os = "macos") {
                    "Start Astra at macOS login"
                } else if cfg!(target_os = "linux") {
                    "systemd user service file"
                } else {
                    "Start Astra with Windows"
                }
            }
            #[cfg(any(windows, target_os = "macos"))]
            Self::SilentStartup => "Silent startup",
            #[cfg(windows)]
            Self::WindowsService => "Windows privilege service",
        }
    }
    pub fn description(self) -> &'static str {
        match self {
            Self::Language => "Interface language. System follows ASTRA_LANG, LANG and the OS locale; --lang on the command line wins for that run.",
            Self::Accent => "Color of the active page tab, key badges and selections.",
            Self::Colors => "Auto uses what the terminal reports. Pick fewer colors if highlights look wrong over SSH or in a basic console.",
            Self::Motion => "Normal animates overlays opening and closing. Reduced and Off show every change at once.",
            Self::Mouse => "Off returns the mouse to the terminal so you can select and copy text.",
            Self::StartPage => "Page shown when a window opens without --view.",
            Self::ExitIp => "Every connect or node switch looks up the exit IP once. On keeps its place in the header and retries a failed lookup; off shows the IP only once found.",
            Self::ExitLatency => "Every connect or node switch measures the TCP handshake through the exit node once. On repeats it at the interval below and keeps its place in the header.",
            Self::ExitInterval => "Seconds between latency rounds, 5–3600. ←→ ±5, Shift ±60.",
            Self::ExitKeepAlive => "On keeps one probe process loaded and idle between rounds, so each round costs only a handshake. Off starts and ends a probe process every round. An idle probe process exits shortly after probes stop.",
            Self::Terminal => "Choose the terminal for the next TUI launch and non-silent startup. The current window stays here. Silent startup does not use a terminal. Press r to scan again.",
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            Self::StartupRegistration => {
                if cfg!(target_os = "macos") {
                    "Open the selected interface at the next macOS login. Silent startup runs in the background. Instance auto_start settings control which instances start. No administrator permission is required."
                } else if cfg!(target_os = "linux") {
                    "Create or remove a user systemd service file for silent startup. Enable it manually with systemctl. Each instance config controls startup with auto_start. Removing the file does not stop running instances."
                } else {
                    "Open the selected interface when the current user signs in to Windows, using the current directories and manager target. Instance auto_start settings control which instances start."
                }
            }
            #[cfg(any(windows, target_os = "macos"))]
            Self::SilentStartup => "At sign-in, start in the background without an interface window. Instance auto_start settings control which instances start. Open Astra to manage them; failures are recorded in startup.log.",
            #[cfg(windows)]
            Self::WindowsService => "Register a local Windows service with one UAC approval so TUN can start silently later. Requires an administrator account. Removing or updating the protected service requires approval again.",
        }
    }
    /// Choice names; language names are shown in their own language.
    pub fn choices(self) -> &'static [&'static str] {
        match self {
            Self::Terminal => &["Auto"], // Dynamic choices are supplied by Ui.
            Self::Language => &["System", "English", "简体中文", "繁體中文"],
            Self::Accent => &["Indigo", "Teal", "Green", "Violet", "Rose", "Amber"],
            Self::Colors => &[
                "Auto",
                "True color",
                "256 colors",
                "16 colors",
                "Monochrome",
            ],
            Self::Motion => &["Normal", "Reduced", "Off"],
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            Self::StartupRegistration => {
                if cfg!(target_os = "linux") {
                    &["Created", "Not created"]
                } else {
                    &["On", "Off"]
                }
            }
            #[cfg(any(windows, target_os = "macos"))]
            Self::SilentStartup => &["On", "Off"],
            #[cfg(windows)]
            Self::WindowsService => &["On", "Off"],
            Self::Mouse | Self::ExitIp | Self::ExitLatency | Self::ExitKeepAlive => &["On", "Off"],
            Self::ExitInterval => &[],
            Self::StartPage => &crate::client::navigation::PAGE_NAMES,
        }
    }
    pub fn get(self, p: &Preferences) -> usize {
        match self {
            Self::Language => p.language as usize,
            Self::Accent => p.accent as usize,
            Self::Colors => p.colors as usize,
            Self::Motion => match p.motion {
                MotionMode::Normal => 0,
                MotionMode::Reduced => 1,
                MotionMode::Off => 2,
            },
            Self::Mouse => usize::from(!p.mouse),
            Self::StartPage => p.start_page.choice_index(),
            Self::ExitIp => usize::from(!p.exit_ip),
            Self::ExitLatency => usize::from(!p.exit_latency),
            Self::ExitInterval => usize::from(EXIT_INTERVAL.clamp(p.exit_interval)),
            Self::ExitKeepAlive => usize::from(!p.exit_keep_alive),
            Self::Terminal => 0, // The cached terminal list resolves the saved ID.
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            Self::StartupRegistration => usize::from(!p.startup_enabled),
            #[cfg(any(windows, target_os = "macos"))]
            Self::SilentStartup => usize::from(!p.silent_startup),
            #[cfg(windows)]
            Self::WindowsService => usize::from(!p.windows_service),
        }
    }
    pub fn set(self, p: &mut Preferences, index: usize) {
        let index = match self.range() {
            Some(range) => usize::from(range.clamp(index.min(usize::from(u16::MAX)) as u16)),
            None => index.min(self.choices().len() - 1),
        };
        match self {
            Self::Language => {
                p.language = [
                    LanguageChoice::System,
                    LanguageChoice::English,
                    LanguageChoice::Simplified,
                    LanguageChoice::Traditional,
                ][index]
            }
            Self::Accent => p.accent = Accent::ALL[index],
            Self::Colors => {
                p.colors = [
                    ColorDepth::Auto,
                    ColorDepth::TrueColor,
                    ColorDepth::Ansi256,
                    ColorDepth::Ansi16,
                    ColorDepth::Monochrome,
                ][index]
            }
            Self::Motion => {
                p.motion = [MotionMode::Normal, MotionMode::Reduced, MotionMode::Off][index]
            }
            Self::Mouse => p.mouse = index == 0,
            Self::StartPage => p.start_page = StartPage::ALL[index],
            Self::ExitIp => p.exit_ip = index == 0,
            Self::ExitLatency => p.exit_latency = index == 0,
            Self::ExitInterval => p.exit_interval = index as u16,
            Self::ExitKeepAlive => p.exit_keep_alive = index == 0,
            Self::Terminal => p.terminal = "auto".into(),
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            Self::StartupRegistration => p.startup_enabled = index == 0,
            #[cfg(any(windows, target_os = "macos"))]
            Self::SilentStartup => p.silent_startup = index == 0,
            #[cfg(windows)]
            Self::WindowsService => p.windows_service = index == 0,
        }
    }
    /// Numeric preferences have a range instead of choices.
    pub fn range(self) -> Option<Range> {
        match self {
            Self::ExitInterval => Some(EXIT_INTERVAL),
            _ => None,
        }
    }
    /// The current value as shown in the row and in notices.
    pub fn value_label(self, p: &Preferences) -> String {
        match self.range() {
            Some(range) => format!("{} {}", self.get(p), t(range.unit)),
            None => self.choice_label(self.get(p)).to_owned(),
        }
    }
    pub fn choice_label(self, index: usize) -> &'static str {
        let name = self.choices()[index];
        if self == Self::Language && index > 0 {
            name
        } else {
            t(name)
        }
    }
}

#[derive(Default)]
pub struct TerminalState {
    pub candidates: Vec<crate::client::terminals::Candidate>,
    pub scan: Option<tokio::task::JoinHandle<Vec<crate::client::terminals::Candidate>>>,
    pub pending: bool,
    pub inside_settings: bool,
    pub picker: Option<String>,
}

pub struct Choice {
    pub id: String,
    pub label: String,
    pub available: bool,
}

impl Client {
    pub fn refresh_program_info(&mut self) {
        self.program_info.refresh = true;
    }
    /// Load preferences at startup and apply all of them.
    pub fn load_preferences(&mut self, path: PathBuf) {
        let (preferences, error) = load(&path);
        self.overlays.preferences_path = Some(path);
        self.preferences = preferences;
        self.apply_preferences(None);
        if let Some(error) = error {
            self.message = error;
        }
    }
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub fn load_startup_context(&mut self, context: &crate::client::windows::Context) {
        self.overlays.startup_context = Some(context.clone());
        match startup_registration::enabled(context) {
            Ok(enabled) => self.preferences.startup_enabled = enabled,
            Err(error) => {
                self.message = tr!("Cannot read startup registration: {}", format!("{error:#}"));
            }
        }
        #[cfg(windows)]
        match astra_platform::windows_service::installed() {
            Ok(installed) => self.preferences.windows_service = installed,
            Err(error) => self.message = tr!("Cannot read Windows service: {}", error.to_string()),
        }
    }

    #[cfg(windows)]
    pub fn change_windows_service(&mut self, enabled: bool) {
        if self.overlays.service_change.is_some() {
            self.message = t("Windows service registration is in progress").into();
            return;
        }
        if self.preferences.windows_service == enabled {
            return;
        }
        let Some(context) = &self.overlays.startup_context else {
            self.message = tr!(
                "Cannot change Windows service: {}",
                "Startup context is unavailable"
            );
            return;
        };
        if crate::client::protocol::target().is_some() {
            self.message = t("Open the local TUI to register the Windows privilege service").into();
            return;
        }
        let bin = context.bin.clone();
        let notify = self.notify.clone();
        self.overlays.service_change = Some(tokio::task::spawn_blocking(move || {
            let result = astra_platform::windows_service::set_installed(&bin, enabled)
                .and_then(|_| astra_platform::windows_service::installed())
                .map_err(|error| error.to_string());
            notify.notify_one();
            result
        }));
        self.message = t("Approve the Windows UAC prompt to change the privilege service").into();
    }

    #[cfg(windows)]
    pub async fn poll_service_change(&mut self) -> bool {
        self.poll_service_change_ready()
    }

    #[cfg(windows)]
    pub fn poll_service_change_ready(&mut self) -> bool {
        if !self
            .overlays
            .service_change
            .as_ref()
            .is_some_and(|task| task.is_finished())
        {
            return false;
        }
        let result = self
            .overlays
            .service_change
            .take()
            .unwrap()
            .now_or_never()
            .expect("finished service registration")
            .map_err(|error| error.to_string())
            .and_then(|result| result);
        match result {
            Ok(installed) => {
                self.preferences.windows_service = installed;
                self.message = format!(
                    "{}: {}",
                    t(Field::WindowsService.label()),
                    Field::WindowsService.value_label(&self.preferences)
                );
            }
            Err(error) => {
                if let Ok(installed) = astra_platform::windows_service::installed() {
                    self.preferences.windows_service = installed;
                }
                self.message = tr!("Cannot change Windows service: {}", error);
            }
        }
        true
    }
    /// Save first so a failed write never presents an unsaved choice as enabled.
    pub fn change_preferences(&mut self, change: impl FnOnce(&mut Preferences)) -> bool {
        let previous = self.preferences.clone();
        change(&mut self.preferences);
        if self.preferences == previous {
            return true;
        }
        if let Err(error) = self.save_preferences() {
            self.preferences = previous;
            self.message = tr!("Cannot save preferences: {}", format!("{error:#}"));
            return false;
        }
        self.apply_preferences(Some(&previous));
        true
    }
    pub fn save_preferences(&self) -> Result<()> {
        let Some(path) = &self.overlays.preferences_path else {
            return Ok(());
        };
        let mut prefs = self.preferences.clone();
        prefs.layout.normalize();
        let data = serde_json::to_vec_pretty(&prefs)?;
        astra_platform::storage::atomic_write_default(path, &data)?;
        Ok(())
    }
    pub fn apply_preferences(&mut self, previous: Option<&Preferences>) {
        let p = self.preferences.clone();
        if previous.is_none_or(|old| old.language != p.language)
            && !(previous.is_none() && crate::client::i18n::command_line_language())
        {
            crate::client::i18n::set_language(p.language.language());
        }
    }
    pub fn choose_setting(&mut self, field: Field, index: usize) {
        if field == Field::Terminal {
            self.choose_terminal(index);
            return;
        }
        #[cfg(windows)]
        if field == Field::WindowsService {
            self.change_windows_service(index == 0);
            return;
        }
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        if field == Field::StartupRegistration {
            let result = self
                .overlays
                .startup_context
                .as_ref()
                .context("Startup context is unavailable")
                .and_then(|context| {
                    if index == 0 {
                        anyhow::ensure!(
                            context.executable.is_file(),
                            "{}: {}",
                            t("Interface executable is unavailable"),
                            context.executable.display()
                        );
                    }
                    startup_registration::set_enabled(
                        context,
                        index == 0,
                        self.preferences.silent_startup,
                    )
                });
            match result {
                Ok(()) => self.preferences.startup_enabled = index == 0,
                Err(error) => {
                    if let Some(context) = &self.overlays.startup_context {
                        if let Ok(enabled) = startup_registration::enabled(context) {
                            self.preferences.startup_enabled = enabled;
                        }
                    }
                    self.message = tr!(
                        "Cannot change startup registration: {}",
                        format!("{error:#}")
                    );
                    return;
                }
            }
            self.message = format!(
                "{}: {}",
                t(field.label()),
                field.value_label(&self.preferences)
            );
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            if let Some(context) = &self.overlays.startup_context {
                if let Ok(path) = startup_registration::managed_path(context) {
                    self.message.push_str(&format!(" · {}", path.display()));
                }
            }
            return;
        }
        #[cfg(any(windows, target_os = "macos"))]
        if field == Field::SilentStartup && self.preferences.startup_enabled {
            let previous = self.preferences.silent_startup;
            let result = self
                .overlays
                .startup_context
                .as_ref()
                .context("Startup context is unavailable")
                .and_then(|context| startup_registration::set_enabled(context, true, index == 0));
            if let Err(error) = result {
                self.message = tr!(
                    "Cannot change startup registration: {}",
                    format!("{error:#}")
                );
                return;
            }
            if !self.change_preferences(|p| p.silent_startup = index == 0) {
                if let Some(context) = &self.overlays.startup_context {
                    if let Err(error) = startup_registration::set_enabled(context, true, previous) {
                        self.message.push_str(&format!(
                            "\n{}",
                            tr!(
                                "Cannot change startup registration: {}",
                                format!("{error:#}")
                            )
                        ));
                    }
                }
                return;
            }
        }
        if !self.change_preferences(|p| field.set(p, index)) {
            return;
        }
        self.message = format!(
            "{}: {}",
            t(field.label()),
            field.value_label(&self.preferences)
        );
    }
    /// Extra instructions for settings whose persisted state belongs to the operating system.
    pub fn setting_details(&self, field: Field) -> Vec<String> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if field == Field::StartupRegistration {
            let mut details = Vec::new();
            if let Some(context) = &self.overlays.startup_context {
                if let Ok(path) = startup_registration::managed_path(context) {
                    details.push(
                        path.display()
                            .to_string()
                            .chars()
                            .filter(|c| !c.is_control())
                            .collect(),
                    );
                }
                if self.preferences.startup_enabled {
                    if let Ok(instructions) = startup_registration::instructions(context) {
                        details.extend(instructions.lines().map(str::to_owned));
                    }
                }
            }
            return details;
        }
        let _ = field;
        Vec::new()
    }
    pub fn setting_save_location(&self, field: Field) -> Option<String> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if field == Field::StartupRegistration {
            return None;
        }
        let _ = field;
        Some(
            self.overlays
                .preferences_path
                .as_ref()
                .map(|path| {
                    let path = path.display().to_string();
                    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
                    tr!("Saved automatically to {}", path)
                })
                .unwrap_or_default(),
        )
    }

    pub fn terminal_choices(&self) -> Vec<Choice> {
        let mut choices = vec![Choice {
            id: "auto".into(),
            label: t("Auto").into(),
            available: true,
        }];
        #[cfg(windows)]
        choices.push(Choice {
            id: "native".into(),
            label: t("Native console").into(),
            available: true,
        });
        for candidate in &self.terminals.candidates {
            if !choices.iter().any(|choice| choice.id == candidate.id) {
                choices.push(Choice {
                    id: candidate.id.clone(),
                    label: candidate
                        .label
                        .chars()
                        .filter(|c| !c.is_control())
                        .collect(),
                    available: true,
                });
            }
        }
        if !choices
            .iter()
            .any(|choice| choice.id == self.preferences.terminal)
        {
            let id = &self.preferences.terminal;
            choices.push(Choice {
                id: id.clone(),
                label: format!(
                    "{} · {}",
                    id.chars().filter(|c| !c.is_control()).collect::<String>(),
                    t("Unavailable")
                ),
                available: false,
            });
        }
        choices
    }

    pub fn setting_index(&self, field: Field) -> usize {
        if field == Field::Terminal {
            self.terminal_choices()
                .iter()
                .position(|c| c.id == self.preferences.terminal)
                .unwrap_or(0)
        } else {
            field.get(&self.preferences)
        }
    }

    pub fn setting_choice_count(&self, field: Field) -> usize {
        if field == Field::Terminal {
            self.terminal_choices().len()
        } else {
            field.choices().len()
        }
    }

    pub fn choose_terminal(&mut self, index: usize) {
        let choices = self.terminal_choices();
        let Some(choice) = choices.get(index) else {
            return;
        };
        if !choice.available {
            self.message =
                t("This terminal is unavailable. Scan again or choose another terminal.").into();
            return;
        }
        if self.change_preferences(|p| p.terminal.clone_from(&choice.id)) {
            self.terminals.picker = None;
            self.message = tr!("Terminal for future windows: {}", &choice.label);
        }
    }

    pub fn request_terminal_scan(&mut self) {
        self.terminals.pending = true;
        self.message = t("Scanning installed terminals…").into();
    }

    /// Called by the event loop, never by rendering or keyboard handlers.
    pub async fn poll_terminal_scan(&mut self) -> bool {
        self.poll_terminal_scan_ready()
    }

    pub fn poll_terminal_scan_ready(&mut self) -> bool {
        let inside = self.page == crate::client::navigation::SETTINGS;
        if inside && !self.terminals.inside_settings {
            self.terminals.pending = true;
        }
        self.terminals.inside_settings = inside;
        if !inside {
            self.terminals.picker = None;
        }
        let mut changed = false;
        if self
            .terminals
            .scan
            .as_ref()
            .is_some_and(|task| task.is_finished())
        {
            match self
                .terminals
                .scan
                .take()
                .unwrap()
                .now_or_never()
                .expect("finished terminal scan")
            {
                Ok(candidates) => {
                    self.terminals.candidates = candidates;
                    if inside {
                        let count = self
                            .terminals
                            .candidates
                            .iter()
                            .filter(|c| c.executable.is_some())
                            .count();
                        self.message = tr!("Found {} installed terminals", count);
                    }
                }
                Err(error) => self.message = tr!("Cannot scan terminals: {}", error.to_string()),
            }
            changed = true;
        }
        if self.terminals.pending && self.terminals.scan.is_none() {
            self.terminals.pending = false;
            let notify = self.notify.clone();
            self.terminals.scan = Some(tokio::task::spawn_blocking(move || {
                let candidates = crate::client::terminals::discover();
                notify.notify_one();
                candidates
            }));
            changed = true;
        }
        changed
    }

    pub fn open_terminal_picker(&mut self) {
        self.terminals.picker = Some(self.preferences.terminal.clone());
    }

    pub fn clear_diagnostic_latch(&mut self) -> crate::client::state::Input {
        crate::client::state::Input::Run(crate::client::protocol::Action::ClearLatch, None)
    }

    pub fn record_audit(
        &mut self,
        operation_id: impl Into<String>,
        action: impl Into<String>,
        status: impl Into<String>,
        ok: bool,
    ) {
        self.audit_trail.push_front(AuditEntry {
            operation_id: operation_id.into(),
            action: action.into(),
            status: status.into(),
            ok,
            timestamp_ms: astra_ipc::progress::now_ms(),
        });
        while self.audit_trail.len() > 32 {
            self.audit_trail.pop_back();
        }
    }
}

#[cfg(test)]
#[path = "test/settings_test.rs"]
mod tests;
