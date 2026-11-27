pub mod app;
pub mod client;
use client::clipboard;
mod diagnostics;
mod editor;
mod entry;
mod explanation;
use client::external_editor;
mod help;
mod highlight;
pub use app::i18n;
#[cfg(test)]
use client::import;
mod logs;
#[cfg(test)]
#[path = "test/lib_manager_test.rs"]
mod manager;
mod nettools;
use client::protocol;
use client::terminals;
mod theme;
use astra_platform::tui_log;
mod ui;
mod windows;
use entry::UI_REFRESH_INTERVAL;

/// Shared terminal application; executable entry points only select an initial view.
pub async fn run() -> anyhow::Result<()> {
    entry::run(None).await
}
pub async fn run_server() -> anyhow::Result<()> {
    entry::run(Some(protocol::Kind::Server)).await
}
pub mod kit;
