//! Local operating-system services shared by all Astra applications.
pub mod client_os;
pub mod egress_os;
#[cfg(windows)]
pub mod elevation;
pub mod lifecycle;
pub mod log_sessions;
pub mod logging;
#[cfg(target_os = "macos")]
pub mod macos_helper;
#[cfg(target_os = "macos")]
pub mod macos_routes;
pub mod mmap;
pub mod platform;
pub mod program_info;
pub mod program_trust;
pub mod storage;
#[cfg(unix)]
pub mod unix_handoff;
#[cfg(windows)]
pub mod windows_service;

pub mod command;
pub mod config_migration;
pub mod diagnostic_path;
pub mod monitor;
pub mod network_snapshot;
pub mod process_routing;
pub mod recovery;
pub mod runtime;
pub mod supervision;
pub mod tui_log;
pub mod instance_settings;
