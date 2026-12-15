//! Independent terminal windows sharing the existing manager, never the UI checkpoint.
use crate::client::i18n::Language;
use anyhow::Result;
use std::{ffi::OsString, path::PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Dashboard,
    Proxies,
    Activity,
    Connections,
    Dns,
    Nodes,
    Rules,
    Doctor,
    Logs,
    Monitor,
    Profiles,
    Settings,
    TuiLog,
    Diagnostics,
}
impl View {
    pub fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "overview" | "dashboard" | "home" => Self::Dashboard,
            "proxies" => Self::Proxies,
            "nodes" => Self::Nodes,
            "activity" => Self::Activity,
            "connections" => Self::Connections,
            "dns" => Self::Dns,
            "rules" | "tools" => Self::Rules,
            "doctor" | "health" => Self::Doctor,
            "diagnostics" => Self::Diagnostics,
            "logs" => Self::Logs,
            "monitor" => Self::Monitor,
            "profiles" => Self::Profiles,
            "settings" => Self::Settings,
            "tui-log" => Self::TuiLog,
            _ => anyhow::bail!("Unknown view: {value}"),
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Dashboard => "overview",
            Self::Proxies => "proxies",
            Self::Activity => "connections",
            Self::Connections => "connections",
            Self::Dns => "dns",
            Self::Nodes => "nodes",
            Self::Rules => "rules",
            Self::Doctor => "diagnostics",
            Self::Logs => "logs",
            Self::Monitor => "monitor",
            Self::Profiles => "profiles",
            Self::Settings => "settings",
            Self::TuiLog => "tui-log",
            Self::Diagnostics => "diagnostics",
        }
    }
    /// Page index shared by the navigation bar (`1`–`9`, `,`).
    pub fn page(self) -> Option<usize> {
        use crate::client::navigation;
        match self {
            Self::Dashboard => Some(navigation::OVERVIEW),
            Self::Proxies | Self::Nodes => Some(navigation::PROXIES),
            Self::Activity | Self::Connections => Some(navigation::CONNECTIONS),
            Self::Dns => Some(navigation::DNS),
            Self::Rules => Some(navigation::RULES),
            Self::Profiles => Some(navigation::PROFILES),
            Self::Logs | Self::TuiLog => Some(navigation::LOGS),
            Self::Monitor => Some(navigation::MONITOR),
            Self::Doctor | Self::Diagnostics => Some(navigation::DIAGNOSTICS),
            Self::Settings => Some(navigation::SETTINGS),
        }
    }
}
#[derive(Debug, Clone, Default)]
pub struct Launch {
    pub view: Option<View>,
    pub instance: Option<String>,
    pub core_socket: Option<PathBuf>,
}
#[derive(Clone)]
pub struct Context {
    pub executable: PathBuf,
    pub home: PathBuf,
    pub config: PathBuf,
    pub bin: PathBuf,
    pub language: Language,
}
impl Context {
    pub fn arguments(&self, launch: &Launch) -> Vec<OsString> {
        let mut args = vec![
            "--state-dir".into(),
            self.home.clone().into_os_string(),
            "--config-dir".into(),
            self.config.clone().into_os_string(),
            "--bin-dir".into(),
            self.bin.clone().into_os_string(),
            "--lang".into(),
            match self.language {
                Language::English => "en",
                Language::Simplified => "zh-CN",
                Language::Traditional => "zh-TW",
            }
            .into(),
        ];
        if let Some(endpoint) = crate::client::protocol::target() {
            args.extend(["--endpoint".into(), endpoint.into_os_string()]);
        }
        if let Some(view) = launch.view {
            args.extend(["--view".into(), view.name().into()]);
        }
        if let Some(instance) = &launch.instance {
            args.extend(["--instance".into(), instance.into()]);
        }
        if let Some(socket) = &launch.core_socket {
            args.extend(["--core-socket".into(), socket.clone().into_os_string()]);
        }
        args
    }
}

#[cfg(test)]
#[path = "test/windows_test.rs"]
mod tests;
