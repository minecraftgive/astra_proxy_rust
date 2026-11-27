//! Persistent control service, independent of every frontend and proxy implementation.
mod manager;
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
