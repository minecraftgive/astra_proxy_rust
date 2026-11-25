//! Pure deployment declarations shared by the service and provisioning tools.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "Deployment", into = "Deployment")]
pub struct ManagerConfig {
    pub state_dir: PathBuf,
    pub config_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub agent: AgentConfig,
    pub runtime_dir: Option<PathBuf>,
    pub local_ipc: LocalIpc,
    pub limits: Limits,
    pub config_file: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Deployment {
    storage: Storage,
    #[serde(default = "default_agent")]
    agent: AgentConfig,
    #[serde(default)]
    local_ipc: LocalIpc,
    #[serde(default)]
    limits: Limits,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Storage {
    state_dir: PathBuf,
    config_dir: PathBuf,
    bin_dir: PathBuf,
    runtime_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    pub id: String,
    pub name: String,
}

fn default_agent() -> AgentConfig {
    AgentConfig {
        id: "local".into(),
        name: "Local host".into(),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LocalIpc {
    pub endpoint: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub concurrent_tasks: usize,
    pub event_buffer: usize,
    pub upload_bytes: u64,
    pub ipc_connections: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            concurrent_tasks: 16,
            event_buffer: 1024,
            upload_bytes: 256 * 1024 * 1024,
            ipc_connections: 64,
        }
    }
}

impl Default for ManagerConfig {
    fn default() -> Self {
        Self {
            state_dir: "state".into(),
            config_dir: "config".into(),
            bin_dir: ".".into(),
            agent: default_agent(),
            runtime_dir: None,
            local_ipc: LocalIpc::default(),
            limits: Limits::default(),
            config_file: None,
        }
    }
}

impl TryFrom<Deployment> for ManagerConfig {
    type Error = String;
    fn try_from(value: Deployment) -> Result<Self, String> {
        Ok(Self {
            state_dir: value.storage.state_dir,
            config_dir: value.storage.config_dir,
            bin_dir: value.storage.bin_dir,
            runtime_dir: value.storage.runtime_dir,
            agent: value.agent,
            local_ipc: value.local_ipc,
            limits: value.limits,
            config_file: None,
        })
    }
}

impl From<ManagerConfig> for Deployment {
    fn from(value: ManagerConfig) -> Self {
        Self {
            storage: Storage {
                state_dir: value.state_dir,
                config_dir: value.config_dir,
                bin_dir: value.bin_dir,
                runtime_dir: value.runtime_dir,
            },
            agent: value.agent,
            local_ipc: value.local_ipc,
            limits: value.limits,
        }
    }
}

impl ManagerConfig {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let mut result: Self = toml::from_str(&std::fs::read_to_string(path)?)?;
        result.resolve_paths(path.parent().unwrap_or(Path::new(".")));
        result.validate()?;
        result.config_file = Some(std::fs::canonicalize(path)?);
        Ok(result)
    }
    pub fn resolve_paths(&mut self, base: &Path) {
        fn resolve(base: &Path, p: &mut PathBuf) {
            if p.is_relative() {
                *p = base.join(&*p);
            }
        }
        for p in [&mut self.state_dir, &mut self.config_dir, &mut self.bin_dir] {
            resolve(base, p);
        }
        for p in [&mut self.runtime_dir, &mut self.local_ipc.endpoint]
            .into_iter()
            .flatten()
        {
            resolve(base, p);
        }
    }
    pub fn endpoint(&self) -> PathBuf {
        self.local_ipc.endpoint.clone().unwrap_or_else(|| {
            self.runtime_dir
                .as_ref()
                .unwrap_or(&self.state_dir)
                .join("management.sock")
        })
    }
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.state_dir != self.config_dir,
            "state_dir and config_dir must differ"
        );
        anyhow::ensure!(
            (1..=1024).contains(&self.limits.concurrent_tasks)
                && (1..=1024).contains(&self.limits.ipc_connections),
            "task and IPC concurrency must be 1..1024"
        );
        anyhow::ensure!(
            (16..=100_000).contains(&self.limits.event_buffer)
                && (1..=4 * 1024 * 1024 * 1024u64).contains(&self.limits.upload_bytes),
            "invalid event or upload limit"
        );
        anyhow::ensure!(
            !self.agent.id.trim().is_empty() && self.agent.id.len() <= 80,
            "stable agent.id is required"
        );
        Ok(())
    }
}

#[cfg(test)]
#[path = "test/config_test.rs"]
mod tests;
