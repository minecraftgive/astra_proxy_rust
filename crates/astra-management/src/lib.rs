//! Management contracts and clients. No daemon or UI implementation belongs here.
pub mod client;
pub mod config;
pub mod maintenance;
mod update_json;
pub mod updates;
pub mod v2;
pub use client::ManagerClient;
pub use v2::{InstanceDetails, StoragePaths};

pub mod server;

pub mod host_control;

pub mod subscription_view;
