use crate::client::tr;
use serde::{Deserialize, Serialize};
use std::io;
pub const FILE: &str = "ui-preferences.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguageChoice {
    #[default]
    System,
    English,
    Simplified,
    Traditional,
}
impl LanguageChoice {
    pub fn language(self) -> Option<crate::client::i18n::Language> {
        use crate::client::i18n::Language;
        match self {
            Self::System => None,
            Self::English => Some(Language::English),
            Self::Simplified => Some(Language::Simplified),
            Self::Traditional => Some(Language::Traditional),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Accent {
    #[default]
    Indigo,
    Teal,
    Green,
    Violet,
    Rose,
    Amber,
}
impl Accent {
    pub const ALL: [Self; 6] = [
        Self::Indigo,
        Self::Teal,
        Self::Green,
        Self::Violet,
        Self::Rose,
        Self::Amber,
    ];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorDepth {
    #[default]
    Auto,
    TrueColor,
    Ansi256,
    Ansi16,
    Monochrome,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartPage {
    #[default]
    Overview,
    Proxies,
    Activity,
    Connections,
    Dns,
    Nodes,
    Rules,
    Doctor,
    Logs,
    Profiles,
    Settings,
}
impl StartPage {
    pub const ALL: [Self; 7] = [
        Self::Overview,
        Self::Proxies,
        Self::Activity,
        Self::Rules,
        Self::Doctor,
        Self::Profiles,
        Self::Settings,
    ];
    pub fn page(self) -> usize {
        use crate::client::navigation;
        match self {
            Self::Overview => navigation::HOME,
            Self::Proxies | Self::Nodes => navigation::PROXIES,
            Self::Activity | Self::Connections | Self::Dns | Self::Logs => navigation::ACTIVITY,
            Self::Rules => navigation::RULES,
            Self::Doctor => navigation::DOCTOR,
            Self::Profiles => navigation::PROFILES,
            Self::Settings => navigation::SETTINGS,
        }
    }
    pub fn choice_index(self) -> usize {
        let target = self.page();
        Self::ALL
            .iter()
            .position(|p| p.page() == target)
            .unwrap_or(0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionMode {
    #[default]
    Normal,
    Reduced,
    Off,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub language: LanguageChoice,
    pub accent: Accent,
    pub colors: ColorDepth,
    pub motion: MotionMode,
    pub mouse: bool,
    pub start_page: StartPage,
    pub terminal: String,
    /// The generated OS startup file is authoritative, not these preferences.
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[serde(skip)]
    pub startup_enabled: bool,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub silent_startup: bool,
    #[cfg(windows)]
    #[serde(skip)]
    pub windows_service: bool,
    /// Look up the exit node's public IP after connecting.
    pub exit_ip: bool,
    /// Measure TCP latency through the exit node every `exit_interval` seconds.
    pub exit_latency: bool,
    pub exit_interval: u16,
    /// Let the manager keep the probe core loaded and idle between rounds.
    pub exit_keep_alive: bool,
    /// Modular page & module/segment layout customization.
    #[serde(default)]
    pub layout: crate::client::layout::UiLayout,
}

impl Preferences {
    pub fn reset_layout(&mut self) {
        self.layout.reset();
    }
}

/// A preference adjusted in steps rather than picked from named choices.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub min: u16,
    pub max: u16,
    pub step: u16,
    /// Step with Shift held.
    pub big: u16,
    pub default: u16,
    pub unit: &'static str,
}
impl Range {
    pub fn clamp(self, value: u16) -> u16 {
        value.clamp(self.min, self.max)
    }
    pub fn nudge(self, value: u16, up: bool, big: bool) -> u16 {
        let step = if big { self.big } else { self.step };
        self.clamp(if up {
            value.saturating_add(step)
        } else {
            value.saturating_sub(step)
        })
    }
}
/// Seconds between exit latency rounds.
pub const EXIT_INTERVAL: Range = Range {
    min: 5,
    max: 3600,
    step: 5,
    big: 60,
    default: 30,
    unit: "s",
};
impl Default for Preferences {
    fn default() -> Self {
        Self {
            language: LanguageChoice::System,
            accent: Accent::Indigo,
            colors: ColorDepth::Auto,
            motion: MotionMode::Normal,
            mouse: true,
            start_page: StartPage::Overview,
            terminal: "auto".into(),
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            startup_enabled: false,
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            silent_startup: false,
            #[cfg(windows)]
            windows_service: false,
            exit_ip: false,
            exit_latency: true,
            exit_interval: EXIT_INTERVAL.default,
            exit_keep_alive: true,
            layout: crate::client::layout::UiLayout::default(),
        }
    }
}

pub fn load(path: &std::path::Path) -> (Preferences, Option<String>) {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Preferences>(&bytes) {
            Ok(mut preferences) => {
                preferences.layout.normalize();
                (preferences, None)
            }
            Err(error) => (
                Preferences::default(),
                Some(tr!(
                    "Cannot read preferences, using defaults: {}",
                    error.to_string()
                )),
            ),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => (Preferences::default(), None),
        Err(error) => (
            Preferences::default(),
            Some(tr!(
                "Cannot read preferences, using defaults: {}",
                error.to_string()
            )),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::layout::{ModuleId, PageId};

    #[test]
    fn legacy_preferences_without_layout_falls_back_to_default() {
        let dir =
            std::env::temp_dir().join(format!("astra-tui-prefs-legacy-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(FILE);
        std::fs::write(&path, br#"{"accent":"teal","mouse":false}"#).unwrap();

        let (prefs, err) = load(&path);
        assert!(err.is_none());
        assert_eq!(prefs.accent, Accent::Teal);
        assert!(!prefs.mouse);
        assert_eq!(prefs.layout, crate::client::layout::UiLayout::default());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn custom_layout_roundtrips_through_preferences_json() {
        let mut prefs = Preferences::default();
        prefs.layout.move_page(PageId::Activity, -1);
        prefs
            .layout
            .toggle_module_visible(PageId::Home, ModuleId::Monitor);
        let json = serde_json::to_string(&prefs).unwrap();
        let mut decoded: Preferences = serde_json::from_str(&json).unwrap();
        decoded.layout.normalize();
        assert_eq!(decoded.layout, prefs.layout);

        decoded.reset_layout();
        assert_eq!(decoded.layout, crate::client::layout::UiLayout::default());
    }
}
