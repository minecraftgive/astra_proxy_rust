pub mod app;
pub mod client;
mod entry;
pub use app::i18n;
pub mod kit;
#[cfg(test)]
#[allow(dead_code)]
#[path = "test/lib_manager_test.rs"]
mod manager;
use client::protocol;
use client::terminals;
pub mod v2;
mod windows;

/// Shared terminal application; executable entry points only select an initial view.
pub async fn run() -> anyhow::Result<()> {
    entry::run(None).await
}
pub async fn run_server() -> anyhow::Result<()> {
    entry::run(Some(protocol::Kind::Server)).await
}
