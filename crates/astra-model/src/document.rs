use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum PathPart {
    Key(String),
    Index(usize),
}
pub type DocumentPath = Vec<PathPart>;
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Windows,
    Macos,
    Linux,
    Other,
}
impl Platform {
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Macos
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }
    pub fn option(self, parent: Option<&str>, key: &str) -> bool {
        match (parent, key) {
            (None, "process_bindings") => self == Self::Windows,
            (None, "tproxy" | "redirect") => self == Self::Linux,
            (None, "tun" | "system_proxy") => self != Self::Other,
            (Some("system_proxy"), "services") => self == Self::Macos,
            _ => true,
        }
    }
}

#[cfg(test)]
#[path = "test/document_test.rs"]
mod tests;
