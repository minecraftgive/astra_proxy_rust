//! Operating-system helpers for Astra client/frontend crates (TUI & GUI).
pub mod clipboard;
#[cfg(windows)]
pub mod console;
pub mod network_interfaces;
pub mod process;
#[cfg(windows)]
pub mod shortcut;
pub mod terminals;

pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

pub fn fish_quote(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}
