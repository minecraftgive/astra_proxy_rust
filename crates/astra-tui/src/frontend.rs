//! Shared client services for native frontends.
pub mod app;
pub mod client;
pub use app::i18n;

#[path = "kit/input.rs"]
mod input;
pub mod kit {
    pub use crate::input::TextInput;
}
