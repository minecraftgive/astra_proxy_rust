//! Resolve registered instance endpoints for frontend actions.
pub use astra_ipc::instance::*;
use anyhow::{Context, Result};
use astra_ipc::management::v2;
use std::path::{Path, PathBuf};

pub async fn resolve_socket(
    manager_socket: &Path,
    instance: &str,
) -> Result<(u32, PathBuf, String)> {
    let snapshot = crate::client::protocol::instances(manager_socket).await?;
    let pid = snapshot
        .rows
        .iter()
        .find(|row| row.instance.name == instance)
        .and_then(|row| row.pid)
        .context("Instance is not running")?;
    let details = snapshot
        .details
        .and_then(|mut map| map.remove(instance))
        .context("Missing instance details")?;
    let control_socket = details
        .control_socket
        .context("Core control socket unavailable")?;
    let boot_id = details
        .boot_id
        .context("Core boot identity unavailable")?;
    Ok((pid, control_socket, boot_id))
}

pub async fn instance_control(
    client: &crate::client::network_diagnostics::Client,
    instance: &str,
) -> Result<(Option<u32>, PathBuf, Option<String>)> {
    let v2::ResponseBody::Instances(items) =
        client.request(v2::RequestBody::Query(v2::Query::Instances)).await?
    else {
        anyhow::bail!("Expected instances list");
    };
    let item = items
        .into_iter()
        .find(|item| item.name == instance)
        .context("Instance unavailable")?;
    let details = item.details.unwrap_or_default();
    let control_socket = details
        .control_socket
        .context("Core control socket unavailable")?;
    Ok((item.pid, control_socket, details.boot_id))
}
