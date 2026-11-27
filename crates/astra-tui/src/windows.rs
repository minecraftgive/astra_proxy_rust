pub use crate::client::windows::*;
#[cfg(all(windows, test))]
use astra_platform::client_os::console::attach_console_io;
#[cfg(windows)]
pub use astra_platform::client_os::console::{prepare_console, report_startup_error, ConsoleMode};
#[cfg(all(windows, test))]
use std::process::Command;
#[cfg(all(windows, test))]
#[path = "test/windows_test.rs"]
mod tests;
