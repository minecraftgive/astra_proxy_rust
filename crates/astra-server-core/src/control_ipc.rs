//! Server control DTO and owner-only local control client for the independent server core.
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub const VERSION: u16 = 2;

#[derive(Serialize, Deserialize)]
pub enum Action {
    Status,
    Stop,
    Reload {
        path: Option<PathBuf>,
    },
    Logs,
    StopIdentified {
        boot_id: String,
        force: bool,
    },
    CommitService {
        boot_id: String,
    },
    /// Additive command; returns internal diagnostics as JSON in Reply.logs.
    Monitor,
}

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub version: u16,
    pub action: Action,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Reply {
    pub version: u16,
    pub error: Option<String>,
    pub pid: u32,
    pub uptime_secs: u64,
    pub active: u64,
    pub accepted: u64,
    pub rejected: u64,
    pub upload: u64,
    pub download: u64,
    pub config: PathBuf,
    pub listeners: Vec<String>,
    pub logs: String,
    pub identity: Option<astra_model::control::Identity>,
}

pub async fn call(path: &Path, action: Action) -> anyhow::Result<Reply> {
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut stream = astra_platform::platform::connect_trusted(path).await?;
        let peer = astra_platform::platform::peer_process_id(&stream)?;
        astra_ipc::send_management(
            &mut stream,
            &Request {
                version: VERSION,
                action,
            },
        )
        .await?;
        let reply: Reply = astra_ipc::receive_management_versioned(&mut stream, VERSION).await?;
        anyhow::ensure!(
            reply.pid == peer
                && reply
                    .identity
                    .as_ref()
                    .is_some_and(|identity| identity.process.pid == peer),
            "Server reply identity does not match IPC peer"
        );
        anyhow::ensure!(
            reply.version == VERSION,
            "server management version mismatch"
        );
        if let Some(error) = &reply.error {
            anyhow::bail!("{error}");
        }
        Ok(reply)
    })
    .await?
}
