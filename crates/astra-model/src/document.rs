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

    /// Filter the runtime copy before deserializing platform-specific settings.
    pub fn filter_core_options(self, config: &mut toml::Table) -> Vec<String> {
        let mut ignored = Vec::new();
        config.retain(|key, value| {
            let supported = self.option(None, key);
            let empty_bindings =
                key == "process_bindings" && value.as_table().is_some_and(|t| t.is_empty());
            if !supported && !empty_bindings {
                ignored.push(key.to_owned());
            }
            supported
        });
        if !self.option(Some("system_proxy"), "services") {
            if let Some(services) = config
                .get_mut("system_proxy")
                .and_then(toml::Value::as_table_mut)
                .and_then(|proxy| proxy.remove("services"))
            {
                if !services.as_array().is_some_and(|list| list.is_empty()) {
                    ignored.push("system_proxy.services".into());
                }
            }
        }
        ignored
    }
}

#[cfg(test)]
#[path = "test/document_test.rs"]
mod tests;
