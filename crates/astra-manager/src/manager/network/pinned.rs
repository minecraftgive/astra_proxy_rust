use super::{selection, DetailedRequest, DiagnosticContext, DiagnosticPlan, Egress};
use anyhow::{Context, Result};
use astra_model::control::Identity;

fn unchanged(before: &Identity, after: &Identity) -> bool {
    before.boot_id == after.boot_id
        && before.process == after.process
        && before.applied == after.applied
}

async fn read_runtime(
    socket: &std::path::Path,
) -> Result<(
    astra_model::runtime::Snapshot,
    Option<astra_model::runtime::EgressStatus>,
)> {
    if let Ok(value) = astra_ipc::control::runtime_telemetry(socket).await {
        if let Ok(view) = serde_json::from_value::<astra_model::runtime::RuntimeView>(value) {
            let egress = view.telemetry.and_then(|t| t.egress.map(|e| *e));
            return Ok((view.snapshot, egress));
        }
    }
    let snapshot = astra_ipc::control::runtime(socket, astra_model::runtime::Command::Snapshot)
        .await
        .context("Read pinning runtime snapshot")?;
    Ok((snapshot, None))
}

fn offline_egress() -> Option<astra_model::runtime::EgressStatus> {
    let adapters = astra_platform::client_os::network_interfaces::adapters(None).ok()?;
    let adapter = adapters.into_iter().find(|adapter| {
        adapter.connected
            && adapter.is_default
            && adapter.kind
                == astra_platform::client_os::network_interfaces::AdapterKind::Physical
    })?;
    Some(astra_model::runtime::EgressStatus {
        mode: "auto".into(),
        configured_interface: None,
        interface: Some(adapter.id),
        friendly_name: adapter.friendly_name,
        gateway: adapter.gateway4.map(|ip| ip.to_string()),
        gateway6: adapter.gateway6.map(|ip| ip.to_string()),
    })
}

impl DiagnosticPlan {
    pub(super) async fn path_context(
        &self,
        context: &DiagnosticContext,
    ) -> astra_model::network_path::PathContext {
        let mut observed = astra_model::network_path::PathContext {
            sampled_at_ms: context.sampled_at_ms.clone(),
            core_tun: None,
            physical: None,
        };
        if let (Some((socket, _)), Some(identity)) = (&self.control, &context.running_core) {
            let current = tokio::time::timeout(std::time::Duration::from_secs(3), async {
                let runtime =
                    astra_ipc::control::runtime(socket, astra_model::runtime::Command::Snapshot)
                        .await?;
                let after = astra_ipc::control::identity(socket).await?;
                anyhow::ensure!(
                    unchanged(identity, &after) && runtime.pid == after.process.pid,
                    "Core changed while observing TUN state"
                );
                Ok::<_, anyhow::Error>(runtime.tun)
            })
            .await;
            if let Ok(Ok(tun)) = current {
                observed.core_tun = Some(tun);
            }
        }
        observed
    }
    pub(super) async fn prepare_pinned(
        &mut self,
        request: &mut DetailedRequest,
        context: &mut DiagnosticContext,
    ) -> Result<()> {
        let Egress::Outbound(tag) = &request.egress else {
            return Ok(());
        };
        let pinned = if let Some((socket, pid)) = self.control.clone() {
            let before = astra_ipc::control::identity(&socket)
                .await
                .context("Read pinning core identity")?;
            anyhow::ensure!(
                Some(before.process.pid) == pid,
                "Core process changed; choose a confirmed concrete node"
            );
            self.refresh().await?;
            let (runtime, runtime_egress) = read_runtime(&socket).await?;
            let after = astra_ipc::control::identity(&socket)
                .await
                .context("Verify pinning core identity")?;
            let digest = astra_ipc::control::bundle_config_digest(
                &self.text,
                self.node_files.as_deref().unwrap_or(&[]),
                self.routing_text.as_deref(),
            );
            anyhow::ensure!(unchanged(&before, &after) && runtime.pid == after.process.pid
                && after.applied.as_ref().is_some_and(|applied| applied.digest == digest && applied.path == self.config_path),
                "Core/configuration changed during pinning; choose a confirmed concrete node and retry");
            let pinned = selection::rebuild_with_nodes(
                Some(&self.config_path),
                &self.text,
                self.node_files.as_deref(),
                tag,
                Some(&runtime),
                runtime_egress.as_ref(),
            )?;
            context.running_core = Some(after);
            context.config_digest = Some(digest.to_string());
            context.config_observation = "matched_running".into();
            pinned
        } else {
            let offline = tokio::task::spawn_blocking(offline_egress)
                .await
                .ok()
                .flatten();
            selection::rebuild_with_nodes(
                Some(&self.config_path),
                &self.text,
                self.node_files.as_deref(),
                tag,
                None,
                offline.as_ref(),
            )?
        };
        context.actual_egress = Egress::Outbound(pinned.leaf_tag.clone());
        context.egress_source = "pinned_request".into();
        context.config_used = true;
        context.selection_chain = pinned.selection_chain.clone();
        context.effective_interface = pinned.effective_interface.clone();
        context.interface_source = pinned.interface_source.clone();
        request.pinned = Some(pinned);
        Ok(())
    }

    pub(super) async fn verify_pinned(
        &self,
        request: &DetailedRequest,
        context: &DiagnosticContext,
    ) -> Result<()> {
        let Some(pinned) = &request.pinned else {
            return Ok(());
        };
        if let Some((socket, pid)) = &self.control {
            let captured = context
                .running_core
                .as_ref()
                .context("Pinned running-core identity is missing")?;
            let before = astra_ipc::control::identity(socket)
                .await
                .context("Recheck pinning core identity")?;
            anyhow::ensure!(
                Some(before.process.pid) == *pid && unchanged(captured, &before),
                "Core reloaded or restarted after pinning; choose a concrete node and retry"
            );
            let (runtime, runtime_egress) = read_runtime(socket)
                .await
                .context("Recheck selected path")?;
            let after = astra_ipc::control::identity(socket)
                .await
                .context("Recheck pinning configuration")?;
            anyhow::ensure!(
                runtime.pid == after.process.pid && unchanged(&before, &after),
                "Core changed during pinning revalidation; retry with a concrete node"
            );
            let current = selection::rebuild_with_nodes(
                Some(&self.config_path),
                &self.text,
                self.node_files.as_deref(),
                &pinned.requested_tag,
                Some(&runtime),
                runtime_egress.as_ref(),
            )?;
            anyhow::ensure!(
                selection::same_path(pinned, &current),
                "Selected path switched after sampling; choose a concrete node and retry"
            );
        }
        Ok(())
    }

    pub(super) async fn sample_resolvers(
        &self,
        request: &mut DetailedRequest,
        context: &mut DiagnosticContext,
    ) {
        request.interface_resolvers.clear();
        if request.resolver.is_some() {
            return;
        }
        let Some(interface) = context.effective_interface.as_ref() else {
            return;
        };
        let sampler = astra_platform::network_snapshot::Sampler::default();
        let snapshot = sampler.sample("diagnostic-context").await;
        request.interface_resolvers = resolver_pool(snapshot, interface);
    }
}

fn resolver_pool(
    snapshot: astra_model::network_state::Snapshot,
    interface: &str,
) -> Vec<astra_model::network_state::Resolver> {
    // Truncation may hide a more-specific scoped resolver. Never guess.
    if snapshot.truncated
        || snapshot.issues.iter().any(|issue| {
            issue.component.starts_with("dns")
                || issue.component.to_ascii_lowercase().contains("nrpt")
        })
        || snapshot.dns.iter().any(|resolver| {
            resolver.interface_id.is_none()
                && (matches!(resolver.scope.as_str(), "policy" | "scoped" | "service")
                    || !resolver.domains.is_empty())
        })
    {
        return vec![];
    }
    let interfaces: Vec<_> = snapshot
        .interfaces
        .iter()
        .filter(|candidate| {
            candidate.id == interface
                || candidate.name == interface
                || candidate.index.to_string() == interface
        })
        .collect();
    let [selected] = interfaces.as_slice() else {
        return vec![];
    };
    if !selected.connected {
        return vec![];
    }
    snapshot
        .dns
        .into_iter()
        .filter(|resolver| {
            resolver.interface_id.as_ref().is_some_and(|id| {
                id == &selected.id || id == &selected.name || id == &selected.index.to_string()
            })
        })
        .map(|mut resolver| {
            // Normalize only after matching the target Agent's concrete adapter.
            resolver.interface_id = Some(interface.to_owned());
            resolver
        })
        .collect()
}

#[cfg(test)]
#[path = "../../test/network_pin_state_test.rs"]
mod tests;
