//! Persistent control service, independent of every frontend and proxy implementation.
mod log_stream;
mod manager;
mod monitor;
mod network;
use astra_ipc::management::subscription_view;
use astra_platform::tui_log;
pub use manager::{atomic_write, private_dir};
pub mod agent;
mod error;
pub mod registry;
mod save;
mod service;
pub use service::{run, run_config};
pub const UI_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);
