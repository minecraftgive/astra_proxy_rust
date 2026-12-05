//! Independent terminal windows sharing the existing manager, never the UI checkpoint.
use crate::client::{i18n::Language, protocol::Kind};
use anyhow::Result;
use std::{ffi::OsString, path::PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Dashboard,
    Proxies,
    Connections,
    Dns,
    Nodes,
    Rules,
    Logs,
    Profiles,
    Settings,
    TuiLog,
    Diagnostics,
}
impl View {
    pub fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "overview" | "dashboard" => Self::Dashboard,
            "proxies" => Self::Proxies,
            "connections" => Self::Connections,
            "dns" => Self::Dns,
            "nodes" => Self::Nodes,
            // Tools were split into Rules (route queries) and Proxies (diagnostics).
            "rules" | "tools" => Self::Rules,
            "logs" => Self::Logs,
            "profiles" => Self::Profiles,
            "settings" => Self::Settings,
            "tui-log" => Self::TuiLog,
            "diagnostics" => Self::Diagnostics,
            _ => anyhow::bail!("Unknown view: {value}"),
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Dashboard => "overview",
            Self::Proxies => "proxies",
            Self::Connections => "connections",
            Self::Dns => "dns",
            Self::Nodes => "nodes",
            Self::Rules => "rules",
            Self::Logs => "logs",
            Self::Profiles => "profiles",
            Self::Settings => "settings",
            Self::TuiLog => "tui-log",
            Self::Diagnostics => "diagnostics",
        }
    }
    /// Page index shared by the page bar, 1–9 and Alt+1–9.
    pub fn page(self) -> Option<usize> {
        use crate::client::navigation;
        match self {
            Self::Dashboard => Some(navigation::OVERVIEW),
            Self::Proxies => Some(navigation::PROXIES),
            Self::Connections => Some(navigation::CONNECTIONS),
            Self::Dns => Some(navigation::DNS),
            Self::Nodes => Some(navigation::NODES),
            Self::Rules => Some(navigation::RULES),
            Self::Logs => Some(navigation::LOGS),
            Self::Profiles => Some(navigation::PROFILES),
            Self::Settings => Some(navigation::SETTINGS),
            _ => None,
        }
    }
}
#[derive(Debug, Clone, Default)]
pub struct Launch {
    pub view: Option<View>,
    pub instance: Option<String>,
    pub kind: Option<Kind>,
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
        if let Some(kind) = launch.kind {
            args.extend([
                "--core".into(),
                match kind {
                    Kind::Core => "core",
                    Kind::Server => "server",
                }
                .into(),
            ]);
        }
        args
    }
}

#[cfg(test)]
#[path = "test/windows_test.rs"]
mod tests;
