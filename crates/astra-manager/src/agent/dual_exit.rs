//! Non-blocking cached dual-exit probe (direct physical interface vs active proxy outbound).
use super::*;
use astra_ipc::management::v2::{DualExitStatus, EventPayload, ExitEndpointInfo};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DualExitKey {
    instance: String,
    outbound: String,
    interface: String,
}

#[derive(Clone)]
struct DualExitEntry {
    status: DualExitStatus,
    updated_at: Instant,
}

#[derive(Default)]
pub(super) struct DualExitCache {
    entries: Arc<Mutex<HashMap<DualExitKey, DualExitEntry>>>,
}

fn probe_to_endpoint(result: Result<astra_model::diagnostics::Probe>) -> ExitEndpointInfo {
    match result {
        Ok(probe) => ExitEndpointInfo {
            ip: probe.ip.map(|ip| ip.to_string()),
            country: None,
            city: None,
            region: None,
            latency_ms: probe.connect_ms.or(Some(probe.elapsed_ms)),
            error: probe.error,
        },
        Err(err) => ExitEndpointInfo {
            error: Some(format!("{err:#}")),
            ..Default::default()
        },
    }
}

pub(super) async fn resolve_probe_target_pub(socket: &Path, config_path: &Path) -> (String, String) {
    if socket.exists() {
        if let Ok(Ok(snap)) = tokio::time::timeout(
            Duration::from_millis(600),
            astra_ipc::control::runtime(socket, astra_model::runtime::Command::Snapshot),
        )
        .await
        {
            let outbound = snap
                .groups
                .iter()
                .find(|g| g.name == "PROXY")
                .or_else(|| snap.groups.first())
                .and_then(|g| g.selected.clone())
                .unwrap_or_else(|| "PROXY".into());
            return (outbound, "runtime".into());
        }
    }
    let outbound =
        crate::manager::read_config_outbound_hint(config_path).unwrap_or_else(|| "PROXY".into());
    (outbound, "auto".into())
}

impl DualExitCache {
    pub(super) async fn probe(
        &self,
        supervisor: crate::manager::InstanceSupervisor,
        registry: crate::registry::Registry,
        instance: String,
        outbound: String,
        interface: String,
        force_refresh: bool,
    ) -> Result<DualExitStatus> {
        let key = DualExitKey {
            instance: instance.clone(),
            outbound: outbound.clone(),
            interface,
        };

        let existing = {
            let guard = self.entries.lock().unwrap();
            guard.get(&key).cloned()
        };

        if let Some(entry) = &existing {
            if entry.status.probing || (!force_refresh && entry.updated_at.elapsed() < CACHE_TTL) {
                return Ok(entry.status.clone());
            }
        }

        let initial = DualExitStatus {
            instance: instance.clone(),
            probing: true,
            sampled_at_ms: registry::now(),
            direct: existing.as_ref().and_then(|e| e.status.direct.clone()),
            proxy: existing.as_ref().and_then(|e| e.status.proxy.clone()),
            error: None,
        };
        {
            let mut guard = self.entries.lock().unwrap();
            guard.insert(
                key.clone(),
                DualExitEntry {
                    status: initial.clone(),
                    updated_at: Instant::now(),
                },
            );
        }

        let entries = Arc::clone(&self.entries);
        tokio::spawn(async move {
            let status = run_dual_exit_background(&supervisor, &instance, &outbound).await;
            {
                let mut guard = entries.lock().unwrap();
                guard.insert(
                    key,
                    DualExitEntry {
                        status: status.clone(),
                        updated_at: Instant::now(),
                    },
                );
            }
            let _ = registry.emit_event(
                None,
                "dual_exit",
                &format!("Dual exit probe completed for {instance}"),
                Some(EventPayload::DualExit(status)),
            );
        });

        Ok(initial)
    }
}

async fn run_dual_exit_background(
    supervisor: &crate::manager::InstanceSupervisor,
    instance: &str,
    outbound: &str,
) -> DualExitStatus {
    let direct_fut = supervisor.exit_probe(
        instance,
        astra_model::diagnostics::ProbeRequest {
            outbound: "DIRECT".into(),
            ip: true,
        },
        None,
    );
    let proxy_fut = supervisor.exit_probe(
        instance,
        astra_model::diagnostics::ProbeRequest {
            outbound: outbound.to_owned(),
            ip: true,
        },
        None,
    );
    let (direct_res, proxy_res) = tokio::join!(direct_fut, proxy_fut);
    let direct = Some(probe_to_endpoint(direct_res));
    let proxy = Some(probe_to_endpoint(proxy_res));
    DualExitStatus {
        instance: instance.to_owned(),
        probing: false,
        sampled_at_ms: registry::now(),
        direct,
        proxy,
        error: None,
    }
}
