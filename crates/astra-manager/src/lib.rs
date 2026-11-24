//! Persistent control service, independent of every frontend and proxy implementation.
mod install;
mod log_stream;
mod maintenance;
mod maintenance_privilege;
mod manager;
mod monitor;
mod network;
use astra_management::subscription_view;
use astra_platform::tui_log;
pub use manager::{atomic_write, private_dir};
pub mod agent;
mod artifacts;
#[cfg(feature = "abandoned-controller")]
pub mod controller;
mod database;
mod error;
mod save;
mod service;
pub mod store;
#[cfg(feature = "abandoned-web")]
mod web_process;
pub use service::{run, run_config};
pub const UI_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);
