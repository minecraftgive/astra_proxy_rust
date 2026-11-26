//! Shared document, schema, i18n, and editor engine. Terminal, transport, and process-free.
mod document;
pub mod edit;
pub mod editor;
pub mod i18n;
pub mod import;
pub mod schema;
pub use crate::tr;
pub use document::Document;
pub use editor::EditorScope;
