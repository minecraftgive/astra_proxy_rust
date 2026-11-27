//! Literal argument quoting for generated shell commands.
pub use astra_platform::client_os::{fish_quote, shell_quote};

#[cfg(test)]
#[path = "test/shell_test.rs"]
mod tests;
