//! Direct core control IPC helpers replacing manager passthrough RPCs.
use crate::management::v2;
use anyhow::Result;
use serde::Serialize;
use std::{
    net::IpAddr,
    path::Path,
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
    pub sampled_at_ms: u64,
    pub status: &'static str,
    pub message: Option<String>,
    pub boot_id: Option<String>,
    pub mappings: Vec<FakeIpMapping>,
}

pub struct TelemetryStream {
    stream: astra_platform::platform::LocalStream,
}

impl TelemetryStream {
    pub async fn next(&mut self) -> Result<astra_model::runtime::TelemetryFrame> {
        let frame: std::result::Result<astra_model::runtime::TelemetryFrame, String> =
            crate::receive_management(&mut self.stream).await?;
        frame.map_err(anyhow::Error::msg)
    }

    pub fn into_inner(self) -> astra_platform::platform::LocalStream {
        self.stream
    }
}

pub fn stopped_monitor(name: &str) -> v2::MonitorSnapshot {
    v2::MonitorSnapshot {
        instance: name.into(),
        sampled_at_ms: crate::progress::now_ms(),
        uptime_secs: 0,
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
            snapshot.memory_bytes = Some(sample.memory_bytes);
            snapshot.virtual_memory_bytes = sample.virtual_memory_bytes;
        }
        Err(error) => push_monitor_error(snapshot, format!("Process metrics: {error:#}")),
    }
}

pub async fn watch_telemetry(
    control_socket: &Path,
    expected_pid: u32,
    expected_boot_id: &str,
    interval_ms: u64,
) -> Result<TelemetryStream> {
    let stream = crate::control::watch_telemetry(
        control_socket,
        expected_pid,
        expected_boot_id,
        interval_ms,
    )
    .await?;
    Ok(TelemetryStream { stream })
}

pub async fn inspect_connection(
    control_socket: &Path,
    expected_pid: u32,
    expected_boot_id: &str,
    connection_id: u64,
) -> Result<astra_model::control::ConnectionInspection> {
    Ok(crate::control::inspect_connection(
        control_socket,
        expected_pid,
        expected_boot_id,
        connection_id,
    )
    .await?)
}

pub async fn runtime_view(
    control_socket: &Path,
    expected_pid: u32,
    expected_boot_id: &str,
) -> Result<astra_model::runtime::RuntimeView> {
    Ok(
        crate::control::runtime_telemetry_verified(control_socket, expected_pid, expected_boot_id)
            .await?,
    )
}

pub async fn runtime_cmd(
    control_socket: &Path,
    expected_pid: u32,
    expected_boot_id: &str,
    command: astra_model::runtime::Command,
) -> Result<astra_model::runtime::Snapshot> {
    Ok(
        crate::control::runtime_verified(control_socket, expected_pid, expected_boot_id, command)
            .await?,
    )
}

pub async fn test_node(
    control_socket: &Path,
    expected_pid: u32,
    expected_boot_id: &str,
    group: Option<String>,
    node: String,
) -> Result<astra_model::runtime::Snapshot> {
    runtime_cmd(
        control_socket,
        expected_pid,
        expected_boot_id,
        astra_model::runtime::Command::TestNode { group, node },
    )
    .await
}

pub async fn test_group_with_progress(
    control_socket: &Path,
    expected_pid: u32,
    expected_boot_id: &str,
    group: String,
    progress: crate::progress::Sender,
) -> Result<astra_model::runtime::Snapshot> {
    crate::progress::scope(
        progress,
        runtime_cmd(
            control_socket,
            expected_pid,
            expected_boot_id,
            astra_model::runtime::Command::TestGroup(group),
        ),
    )
    .await
}

pub async fn select_fastest(
    control_socket: &Path,
    expected_pid: u32,
    expected_boot_id: &str,
    group: String,
) -> Result<astra_model::runtime::Snapshot> {
    runtime_cmd(
        control_socket,
        expected_pid,
        expected_boot_id,
        astra_model::runtime::Command::SelectFastest { group },
    )
    .await
}

pub async fn explain_route(
    control_socket: &Path,
    expected_pid: u32,
    expected_boot_id: &str,
    request: astra_model::RouteRequest,
) -> Result<astra_model::control::RouteExplanation> {
    Ok(crate::control::explain_route_verified(
        control_socket,
        expected_pid,
        expected_boot_id,
        request,
    )
    .await?)
}

pub async fn fake_ip_lookup(
    control_socket: &Path,
    instance: &str,
    expected_pid: u32,
    expected_boot_id: &str,
    addresses: Vec<String>,
) -> Result<FakeIpLookupReply> {
    let parsed: Vec<IpAddr> = addresses
        .iter()
        .map(|s| s.parse())
        .collect::<Result<_, _>>()?;
    let response = crate::control::fake_ip_lookup_verified(
        control_socket,
        expected_pid,
        expected_boot_id,
        parsed,
    )
    .await?;
    anyhow::ensure!(
        response.boot_id == expected_boot_id,
        "核心在查询期间已重启，请重新查询映射"
    );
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
        sampled_at_ms: crate::progress::now_ms(),
        status: "ok",
        message: None,
        boot_id: Some(response.boot_id),
        mappings,
    })
}

pub async fn monitor_snapshot(
    name: &str,
    pid: Option<u32>,
    expected_boot_id: Option<&str>,
    control_socket: Option<&Path>,
) -> Result<v2::MonitorSnapshot> {
    let mut snapshot = stopped_monitor(name);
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
        tokio::time::timeout(Duration::from_secs(2), async {
            match expected_boot_id {
                Some(boot_id) => {
                    crate::control::request_verified(
                        socket,
                        pid,
                        boot_id,
                        astra_model::control::Command::Status,
                    )
                    .await
                }
                None => {
                    crate::control::request(socket, astra_model::control::Command::Status).await
                }
            }
        }),
        async {
            let result = tokio::time::timeout(Duration::from_secs(2), async {
                match expected_boot_id {
                    Some(boot_id) => {
                        crate::control::runtime_verified(
                            socket,
                            pid,
                            boot_id,
                            astra_model::runtime::Command::Snapshot,
                        )
                        .await
                    }
                    None => {
                        crate::control::runtime(socket, astra_model::runtime::Command::Snapshot)
                            .await
                    }
                }
            })
            .await??;
            anyhow::ensure!(result.pid == pid, "Core PID changed");
            Ok::<_, anyhow::Error>((result, crate::progress::now_ms()))
        },
        tokio::time::timeout(Duration::from_secs(3), async {
            match expected_boot_id {
                Some(boot_id) => crate::control::monitor_verified(socket, pid, boot_id).await,
                None => crate::control::monitor(socket).await,
            }
        }),
    );
    apply_process_sample(&mut snapshot, sample);
    match status {
        Ok(Ok(status)) if status.pid == pid => {
            snapshot.uptime_secs = status.uptime_secs;
        }
        Ok(Ok(_)) => anyhow::bail!("Core PID changed during monitor sample"),
        Ok(Err(error)) => push_monitor_error(&mut snapshot, format!("Core status: {error:#}")),
        Err(_) => push_monitor_error(&mut snapshot, "Core status timed out"),
    }
    match runtime {
        Ok((runtime, sampled_at_ms)) => {
            snapshot.sampled_at_ms = sampled_at_ms;
            snapshot.upload_bytes = Some(runtime.upload);
            snapshot.download_bytes = Some(runtime.download);
            snapshot.active_connections = u32::try_from(runtime.active).ok();
            snapshot.total_connections = Some(runtime.total);
        }
        Err(error) => push_monitor_error(&mut snapshot, format!("Network metrics: {error:#}")),
    }
    match internal {
        Ok(Ok(value)) => snapshot.internal = Some(value),
        Ok(Err(error)) => push_monitor_error(&mut snapshot, format!("Internal metrics: {error:#}")),
        Err(_) => push_monitor_error(&mut snapshot, "Internal metrics timed out"),
    }
    Ok(snapshot)
}
