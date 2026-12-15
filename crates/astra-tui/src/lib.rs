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
#[cfg(test)]
use astra_platform::tui_log;
mod ui;
mod windows;
use entry::UI_REFRESH_INTERVAL;

/// Shared terminal application.
pub async fn run() -> anyhow::Result<()> {
    entry::run().await
}
pub mod kit;
