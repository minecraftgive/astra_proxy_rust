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
    pub palette: Option<(ThemeId, Accent, Density, bool, ColorDepth)>,
    pub motion: Option<MotionMode>,
    pub mouse: Option<bool>,
}
pub fn effects(previous: Option<&Preferences>, p: &Preferences) -> PreferenceEffects {
    PreferenceEffects {
        palette: previous
            .is_none_or(|old| {
                old.theme != p.theme
                    || old.accent != p.accent
                    || old.density != p.density
                    || old.transparent_background != p.transparent_background
                    || old.colors != p.colors
            })
            .then_some((
                p.theme,
                p.accent,
                p.density,
                p.transparent_background,
                p.colors,
            )),
        motion: previous
            .is_none_or(|old| old.motion != p.motion)
            .then_some(p.motion),
        mouse: (previous.is_some_and(|old| old.mouse != p.mouse)
            || (previous.is_none() && !p.mouse))
            .then_some(p.mouse),
    }
}

pub const UNIX_SOCKET_MAX_BYTES: usize = 104;

/// 7 global settings categories per DESIGN.md §1.3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsCategory {
    General,
    Appearance,
    Layout,
    Network,
    EditorAndTerminal,
    StorageAndAudit,
    About,
}

pub const SETTINGS_CATEGORIES: [SettingsCategory; 7] = [
    SettingsCategory::General,
    SettingsCategory::Appearance,
    SettingsCategory::Layout,
    SettingsCategory::Network,
    SettingsCategory::EditorAndTerminal,
    SettingsCategory::StorageAndAudit,
    SettingsCategory::About,
];

impl SettingsCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Layout => "Layout",
            Self::Network => "Network",
            Self::EditorAndTerminal => "Editor & Terminal",
            Self::StorageAndAudit => "Storage & Audit",
            Self::About => "About",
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
    Theme,
    Accent,
    Density,
    TransparentBackground,
    Colors,
    NavStyle,
    Motion,
    Mouse,
    ConfirmQuitDrafts,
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
    Field::Theme,
    Field::Accent,
    Field::Density,
    Field::TransparentBackground,
    Field::Colors,
    Field::NavStyle,
    Field::Motion,
    Field::Mouse,
    Field::ConfirmQuitDrafts,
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
    ("Appearance", 0..8),
    ("Interaction", 8..11),
    ("Exit probe", 11..15),
    ("Startup", 15..ALL_FIELDS.len()),
];

impl Field {
    pub fn label(self) -> &'static str {
        match self {
            Self::Language => "Language",
            Self::Theme => "Theme",
            Self::Accent => "Accent color",
            Self::Density => "Density",
            Self::TransparentBackground => "Transparent background",
            Self::Colors => "Color depth",
            Self::NavStyle => "Nav style",
            Self::Motion => "Motion",
            Self::Mouse => "Mouse",
            Self::ConfirmQuitDrafts => "Confirm quit with drafts",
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
            Self::Theme => "Color theme preset: auto, dark, light, midnight, high contrast, high contrast light, or nord.",
            Self::Accent => "Color of active tabs, focused borders, key caps and selections.",
            Self::Density => "Auto uses compact borderless panels below 120 cols and comfortable rounded cards at 120+ cols.",
            Self::TransparentBackground => "On uses your terminal's own background; off fills the theme canvas and card surfaces.",
            Self::Colors => "Auto uses what the terminal reports. Pick fewer colors if highlights look wrong over SSH or in a basic console.",
            Self::NavStyle => "Auto shows a 20-col sidebar at 120+ cols and a tab bar at 80–119 cols.",
            Self::Motion => "Normal animates spinners. Reduced and Off show static indicators.",
            Self::Mouse => "Off returns the mouse to the terminal so you can select and copy text.",
            Self::ConfirmQuitDrafts => "Prompt to save or discard unsaved configuration drafts before leaving the TUI.",
            Self::StartPage => "Page shown when a window opens without --view.",
            Self::ExitIp => "Every connect or node switch looks up the exit IP once.",
            Self::ExitLatency => "Every connect or node switch measures TCP latency through the exit node.",
            Self::ExitInterval => "Seconds between latency rounds, 5–3600. ←→ ±5, Shift ±60.",
            Self::ExitKeepAlive => "Keep one probe process loaded and idle between rounds.",
            Self::Terminal => "Choose the terminal for the next TUI launch and non-silent startup. Press r to scan again.",
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            Self::StartupRegistration => {
                if cfg!(target_os = "macos") {
                    "Open the selected interface at the next macOS login. Instance auto_start controls which profiles start."
                } else if cfg!(target_os = "linux") {
                    "Create or remove a user systemd service file for silent startup."
                } else {
                    "Open the selected interface when signing in to Windows."
                }
            }
            #[cfg(any(windows, target_os = "macos"))]
            Self::SilentStartup => "At sign-in, start in the background without opening a window.",
            #[cfg(windows)]
            Self::WindowsService => "Register a local Windows service with one UAC approval so TUN can start silently.",
        }
    }
    /// Choice names; language names are shown in their own language.
    pub fn choices(self) -> &'static [&'static str] {
        match self {
            Self::Terminal => &["Auto"],
            Self::Language => &["System", "English", "简体中文", "繁體中文"],
            Self::Theme => &[
                "Auto",
                "Dark",
                "Light",
                "Midnight",
                "High contrast",
                "High contrast light",
                "Nord",
            ],
            Self::Accent => &["Indigo", "Teal", "Green", "Violet", "Rose", "Amber"],
            Self::Density => &["Auto", "Compact", "Comfortable"],
            Self::TransparentBackground => &["On", "Off"],
            Self::Colors => &[
                "Auto",
                "True color",
                "256 colors",
                "16 colors",
                "Monochrome",
            ],
            Self::NavStyle => &["Auto", "Tabs", "Sidebar"],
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
            Self::Mouse
            | Self::ConfirmQuitDrafts
            | Self::ExitIp
            | Self::ExitLatency
            | Self::ExitKeepAlive => &["On", "Off"],
            Self::ExitInterval => &[],
            Self::StartPage => &[
                "Overview",
                "Proxies",
                "Connections",
                "DNS",
                "Rules",
                "Profiles",
                "Logs",
                "Monitor",
                "Diagnostics",
                "Settings",
            ],
        }
    }
    pub fn get(self, p: &Preferences) -> usize {
        match self {
            Self::Language => p.language as usize,
            Self::Theme => p.theme as usize,
            Self::Accent => p.accent as usize,
            Self::Density => p.density as usize,
            Self::TransparentBackground => usize::from(!p.transparent_background),
            Self::Colors => p.colors as usize,
            Self::NavStyle => p.nav_style as usize,
            Self::Motion => match p.motion {
                MotionMode::Normal => 0,
                MotionMode::Reduced => 1,
                MotionMode::Off => 2,
            },
            Self::Mouse => usize::from(!p.mouse),
            Self::ConfirmQuitDrafts => usize::from(!p.confirm_quit_drafts),
            Self::StartPage => p.start_page.choice_index(),
            Self::ExitIp => usize::from(!p.exit_ip),
            Self::ExitLatency => usize::from(!p.exit_latency),
            Self::ExitInterval => usize::from(EXIT_INTERVAL.clamp(p.exit_interval)),
            Self::ExitKeepAlive => usize::from(!p.exit_keep_alive),
            Self::Terminal => 0,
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
            Self::Theme => p.theme = ThemeId::ALL[index],
            Self::Accent => p.accent = Accent::ALL[index],
            Self::Density => p.density = Density::ALL[index],
            Self::TransparentBackground => p.transparent_background = index == 0,
            Self::Colors => {
                p.colors = [
                    ColorDepth::Auto,
                    ColorDepth::TrueColor,
                    ColorDepth::Ansi256,
                    ColorDepth::Ansi16,
                    ColorDepth::Monochrome,
                ][index]
            }
            Self::NavStyle => p.nav_style = NavStyle::ALL[index],
            Self::Motion => {
                p.motion = [MotionMode::Normal, MotionMode::Reduced, MotionMode::Off][index]
            }
            Self::Mouse => p.mouse = index == 0,
            Self::ConfirmQuitDrafts => p.confirm_quit_drafts = index == 0,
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
