//! Direct core and server control IPC helpers replacing manager passthrough RPCs.
use anyhow::{Context, Result};
use astra_ipc::management::v2;
use astra_model::CoreKind;
use serde::Serialize;
use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};

#[derive(Debug, Clone, Serialize)]
pub struct FakeIpMapping {
    pub address: String,
    pub domain: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FakeIpLookupReply {
    pub schema_version: u16,
    pub instance: String,
    pub sampled_at_ms: String,
    pub status: &'static str,
    pub message: Option<String>,
    pub boot_id: Option<String>,
    pub mappings: Vec<FakeIpMapping>,
}

pub fn now_ms_string() -> String {
    astra_ipc::progress::now_ms().to_string()
}

pub fn stopped_monitor(name: &str) -> v2::MonitorSnapshot {
    v2::MonitorSnapshot {
        instance: name.into(),
        sampled_at_ms: now_ms_string(),
        uptime_secs: "0".into(),
        ..Default::default()
    }
}

fn push_monitor_error(snapshot: &mut v2::MonitorSnapshot, message: impl std::fmt::Display) {
    let previous = snapshot.error.take();
    snapshot.error = Some(match previous {
        Some(old) => format!("{old}; {message}"),
        None => message.to_string(),
    });
}

async fn sample_process(pid: u32) -> Result<astra_platform::monitor::ProcessSample> {
    tokio::task::spawn_blocking(move || {
        static SAMPLER: OnceLock<Mutex<astra_platform::monitor::Sampler>> = OnceLock::new();
        SAMPLER
            .get_or_init(Default::default)
            .lock()
            .map_err(|_| std::io::Error::other("Monitor sampler unavailable"))?
            .sample(pid)
    })
    .await?
    .map_err(Into::into)
}

fn apply_process_sample(
    snapshot: &mut v2::MonitorSnapshot,
    sample: Result<astra_platform::monitor::ProcessSample>,
) {
    match sample {
        Ok(sample) => {
            snapshot.cpu_percent = sample.cpu_percent;
            snapshot.memory_bytes = Some(sample.memory_bytes.to_string());
            snapshot.virtual_memory_bytes = sample.virtual_memory_bytes.map(|n| n.to_string());
        }
        Err(error) => push_monitor_error(snapshot, format!("Process metrics: {error:#}")),
    }
}

pub async fn resolve_socket(
    manager_socket: &Path,
    instance: &str,
) -> Result<(Option<u32>, PathBuf, Option<String>)> {
    let snapshot = crate::client::protocol::instances(manager_socket).await?;
    let pid = snapshot
        .rows
        .iter()
        .find(|row| row.instance.name == instance)
        .and_then(|row| row.pid);
    let details = snapshot
        .details
        .and_then(|mut map| map.remove(instance))
        .context("Missing instance details")?;
    let control_socket = details
        .control_socket
        .context("Core control socket unavailable")?;
    Ok((pid, control_socket, details.boot_id))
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

pub async fn runtime_view(
    control_socket: &Path,
    expected_pid: Option<u32>,
    expected_boot_id: Option<&str>,
) -> Result<astra_model::runtime::RuntimeView> {
    let value = astra_ipc::control::runtime_telemetry(control_socket).await?;
    let view: astra_model::runtime::RuntimeView = serde_json::from_value(value)?;
    if let Some(pid) = expected_pid {
        anyhow::ensure!(view.snapshot.pid == pid, "Core PID mismatch");
    }
    if let Some(boot_id) = expected_boot_id {
        anyhow::ensure!(
            view.telemetry
                .as_ref()
                .map(|telemetry| telemetry.host_boot_id.as_str())
                == Some(boot_id),
            "Core boot ID mismatch"
        );
    }
    Ok(view)
}

pub async fn runtime_cmd(
    control_socket: &Path,
    command: astra_model::runtime::Command,
    expected_pid: Option<u32>,
    expected_boot_id: Option<&str>,
) -> Result<astra_model::runtime::Snapshot> {
    if expected_boot_id.is_some() || expected_pid.is_some() {
        let identity = astra_ipc::control::identity(control_socket).await?;
        if let Some(pid) = expected_pid {
            anyhow::ensure!(identity.process.pid == pid, "Core PID mismatch");
        }
        if let Some(boot_id) = expected_boot_id {
            anyhow::ensure!(identity.boot_id == boot_id, "Core boot ID mismatch");
        }
    }
    let snapshot = astra_ipc::control::runtime(control_socket, command).await?;
    if let Some(pid) = expected_pid {
        anyhow::ensure!(snapshot.pid == pid, "Core PID mismatch");
    }
    Ok(snapshot)
}

pub async fn explain_route(
    control_socket: &Path,
    expected_pid: Option<u32>,
    expected_boot_id: Option<&str>,
    request: astra_model::RouteRequest,
) -> Result<astra_model::control::RouteExplanation> {
    if let Some(boot_id) = expected_boot_id {
        let identity = astra_ipc::control::identity(control_socket).await?;
        anyhow::ensure!(identity.boot_id == boot_id, "Core boot ID mismatch");
        if let Some(pid) = expected_pid {
            anyhow::ensure!(identity.process.pid == pid, "Core PID mismatch");
        }
    }
    let explanation = astra_ipc::control::explain_route(control_socket, request).await?;
    if let Some(pid) = expected_pid {
        anyhow::ensure!(explanation.pid == pid, "Core PID mismatch");
    }
    Ok(explanation)
}

pub async fn fake_ip_lookup(
    control_socket: &Path,
    instance: &str,
    expected_boot_id: Option<&str>,
    addresses: Vec<String>,
) -> Result<FakeIpLookupReply> {
    let parsed: Vec<IpAddr> = addresses
        .iter()
        .map(|s| s.parse())
        .collect::<Result<_, _>>()?;
    let response = astra_ipc::control::fake_ip_lookup(control_socket, parsed).await?;
    if let Some(boot_id) = expected_boot_id {
        anyhow::ensure!(
            response.boot_id == boot_id,
            "核心在查询期间已重启，请重新查询映射"
        );
    }
    let mappings = match response.outcome {
        astra_model::control::FakeIpLookupOutcome::Mappings(items) => {
            anyhow::ensure!(
                items.len() == addresses.len()
                    && items
                        .iter()
                        .zip(&addresses)
                        .all(|(mapping, expected)| mapping.address.to_string() == *expected),
                "协议错误：Fake-IP 响应地址与请求不一致"
            );
            items
                .into_iter()
                .map(|mapping| FakeIpMapping {
                    address: mapping.address.to_string(),
                    domain: mapping.domain,
                })
                .collect()
        }
        astra_model::control::FakeIpLookupOutcome::InvalidRequest(message) => {
            anyhow::bail!("{message}");
        }
        astra_model::control::FakeIpLookupOutcome::CoreChanged => {
            anyhow::bail!("核心在查询期间已重启，请重新查询映射");
        }
        astra_model::control::FakeIpLookupOutcome::Failed(message) => {
            anyhow::bail!("{message}");
        }
    };
    Ok(FakeIpLookupReply {
        schema_version: 1,
        instance: instance.into(),
        sampled_at_ms: now_ms_string(),
        status: "ok",
        message: None,
        boot_id: Some(response.boot_id),
        mappings,
    })
}

pub async fn monitor_snapshot(
    name: &str,
    kind: CoreKind,
    pid: Option<u32>,
    control_socket: Option<&Path>,
) -> Result<v2::MonitorSnapshot> {
    let mut snapshot = stopped_monitor(name);
    if kind == CoreKind::Server {
        let Some(socket) = control_socket else {
            return Ok(snapshot);
        };
        if !astra_platform::platform::endpoint_path(socket).exists() {
            return Ok(snapshot);
        }
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            astra_ipc::management::server::call(
                socket,
                astra_ipc::management::server::Action::Status,
            ),
        )
        .await;
        let status = match result {
            Ok(Ok(status)) => status,
            Ok(Err(error)) => {
                push_monitor_error(&mut snapshot, format!("Server status: {error:#}"));
                return Ok(snapshot);
            }
            Err(_) => {
                push_monitor_error(&mut snapshot, "Server status timed out");
                return Ok(snapshot);
            }
        };
        snapshot.pid = Some(status.pid);
        snapshot.sampled_at_ms = now_ms_string();
        snapshot.uptime_secs = status.uptime_secs.to_string();
        snapshot.upload_bytes = Some(status.upload.to_string());
        snapshot.download_bytes = Some(status.download.to_string());
        snapshot.active_connections = u32::try_from(status.active).ok();
        snapshot.total_connections = Some(status.accepted.to_string());
        let (sample, internal) = tokio::join!(
            sample_process(status.pid),
            tokio::time::timeout(
                Duration::from_secs(2),
                astra_ipc::management::server::call(
                    socket,
                    astra_ipc::management::server::Action::Monitor,
                ),
            )
        );
        apply_process_sample(&mut snapshot, sample);
        match internal {
            Ok(Ok(value)) if value.pid == status.pid => match serde_json::from_str(&value.logs) {
                Ok(internal) => snapshot.internal = Some(internal),
                Err(error) => {
                    push_monitor_error(&mut snapshot, format!("Internal metrics: {error}"))
                }
            },
            Ok(Ok(_)) => anyhow::bail!("Server PID changed during monitor sample"),
            Ok(Err(error)) => {
                push_monitor_error(&mut snapshot, format!("Internal metrics: {error:#}"))
            }
            Err(_) => push_monitor_error(&mut snapshot, "Internal metrics timed out"),
        }
        return Ok(snapshot);
    }

    let Some(pid) = pid else {
        return Ok(snapshot);
    };
    snapshot.pid = Some(pid);
    let Some(socket) = control_socket else {
        apply_process_sample(&mut snapshot, sample_process(pid).await);
        push_monitor_error(&mut snapshot, "Core control socket unavailable");
        return Ok(snapshot);
    };
    let (sample, status, runtime, internal) = tokio::join!(
        sample_process(pid),
        tokio::time::timeout(
            Duration::from_secs(2),
            astra_ipc::control::request(socket, astra_model::control::Command::Status),
        ),
        async {
            if kind != CoreKind::Core {
                return Ok(None);
            }
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                astra_ipc::control::runtime(socket, astra_model::runtime::Command::Snapshot),
            )
            .await??;
            anyhow::ensure!(result.pid == pid, "Core PID changed");
            Ok::<_, anyhow::Error>(Some((result, now_ms_string())))
        },
        tokio::time::timeout(Duration::from_secs(3), astra_ipc::control::monitor(socket)),
    );
    apply_process_sample(&mut snapshot, sample);
    match status {
        Ok(Ok(status)) if status.pid == pid => {
            snapshot.uptime_secs = status.uptime_secs.to_string();
        }
        Ok(Ok(_)) => anyhow::bail!("Core PID changed during monitor sample"),
        Ok(Err(error)) => push_monitor_error(&mut snapshot, format!("Core status: {error:#}")),
        Err(_) => push_monitor_error(&mut snapshot, "Core status timed out"),
    }
    match runtime {
        Ok(Some((runtime, sampled_at_ms))) => {
            snapshot.sampled_at_ms = sampled_at_ms;
            snapshot.upload_bytes = Some(runtime.upload.to_string());
            snapshot.download_bytes = Some(runtime.download.to_string());
            snapshot.active_connections = u32::try_from(runtime.active).ok();
            snapshot.total_connections = Some(runtime.total.to_string());
        }
        Ok(None) => {}
        Err(error) => push_monitor_error(&mut snapshot, format!("Network metrics: {error:#}")),
    }
    match internal {
        Ok(Ok(value)) => snapshot.internal = Some(value),
        Ok(Err(error)) => push_monitor_error(&mut snapshot, format!("Internal metrics: {error:#}")),
        Err(_) => push_monitor_error(&mut snapshot, "Internal metrics timed out"),
    }
    Ok(snapshot)
}
