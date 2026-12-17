//! Global physical-interface discovery and explicit-binding helpers across all proxy modes.
use anyhow::Result;
use astra_model::{
    config::proxy::{EgressConfig, GatewayMode, InterfaceMode},
    runtime::EgressStatus,
};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct PhysicalEgress {
    pub interface: String,
    pub gateway: Option<std::net::Ipv4Addr>,
    pub gateway6: Option<std::net::Ipv6Addr>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DirectRouteTable {
    routes: Vec<(ipnet::IpNet, String)>,
}

impl DirectRouteTable {
    pub(crate) fn from_routes(mut routes: Vec<(ipnet::IpNet, String)>) -> Self {
        for (net, _) in &mut routes {
            *net = net.trunc();
        }
        routes.sort_by(|a, b| b.0.prefix_len().cmp(&a.0.prefix_len()));
        Self { routes }
    }

    pub(crate) fn lookup(&self, ip: std::net::IpAddr) -> Option<&str> {
        self.routes
            .iter()
            .find(|(net, _)| net.contains(&ip))
            .map(|(_, iface)| iface.as_str())
    }
}

pub(crate) fn settled_update(
    previous: &EgressConfig,
    observed: EgressConfig,
    pending: &mut Option<EgressConfig>,
) -> bool {
    if &observed == previous {
        *pending = None;
        return false;
    }
    if pending.as_ref() != Some(&observed) {
        *pending = Some(observed);
        return false;
    }
    true
}

/// Resolve runtime interface & gateways without ever rewriting the user's configured mode.
pub(crate) fn prepare_egress(
    egress: &mut EgressConfig,
    tun: Option<&crate::mode_config::Tun>,
) -> Result<DirectRouteTable> {
    let tun_enabled = tun.is_some();
    let exclude = tun.and_then(|t| t.name.as_deref());
    egress.resolved_interface = None;
    egress.resolved_friendly_name = None;
    egress.resolved_gateway = None;
    egress.resolved_gateway6 = None;

    match &egress.interface {
        InterfaceMode::Named(raw) => {
            let resolved = astra_platform::egress_os::resolve_interface_name(raw)?;
            anyhow::ensure!(
                exclude != Some(resolved.as_str()),
                "TUN cannot be its own egress"
            );
            #[cfg(windows)]
            let (detected, table) = (
                super::windows_network::physical_egress(Some(&resolved), exclude)?,
                super::windows_network::direct_routes(exclude),
            );
            #[cfg(not(windows))]
            let (detected, table) = {
                let (detected, table) =
                    super::unix_network::inspect_egress_and_direct_routes(Some(&resolved), exclude);
                (detected?, table)
            };
            egress.resolved_interface = Some(detected.interface.clone());
            egress.resolved_friendly_name =
                astra_platform::egress_os::friendly_interface_name(&detected.interface);
            if matches!(egress.gateway, GatewayMode::Auto) {
                egress.resolved_gateway = detected.gateway;
            }
            if matches!(egress.gateway6, GatewayMode::Auto) {
                egress.resolved_gateway6 = detected.gateway6;
            }
            Ok(table)
        }
        InterfaceMode::Auto => {
            #[cfg(windows)]
            let (detected, table) = (
                super::windows_network::physical_egress(None, exclude),
                super::windows_network::direct_routes(exclude),
            );
            #[cfg(not(windows))]
            let (detected, table) =
                super::unix_network::inspect_egress_and_direct_routes(None, exclude);
            match detected {
                Ok(detected) => {
                    anyhow::ensure!(
                        exclude != Some(detected.interface.as_str()),
                        "TUN cannot be its own egress"
                    );
                    egress.resolved_interface = Some(detected.interface.clone());
                    egress.resolved_friendly_name =
                        astra_platform::egress_os::friendly_interface_name(&detected.interface);
                    if matches!(egress.gateway, GatewayMode::Auto) {
                        egress.resolved_gateway = detected.gateway;
                    }
                    if matches!(egress.gateway6, GatewayMode::Auto) {
                        egress.resolved_gateway6 = detected.gateway6;
                    }
                }
                Err(error) => {
                    if tun_enabled {
                        return Err(error);
                    }
                    tracing::debug!(%error, "no active physical default route while TUN is off; using OS routing");
                }
            }
            Ok(table)
        }
        InterfaceMode::System => {
            if !tun_enabled && !egress.needs_discovery(false) {
                // OS routing handles direct connections when TUN is off and no
                // automatic gateway discovery is requested.
                return Ok(DirectRouteTable::default());
            }
            #[cfg(windows)]
            let (detected, table) = (
                super::windows_network::physical_egress(None, exclude),
                super::windows_network::direct_routes(exclude),
            );
            #[cfg(not(windows))]
            let (detected, table) =
                super::unix_network::inspect_egress_and_direct_routes(None, exclude);
            match detected {
                Ok(detected) => {
                    if tun_enabled {
                        anyhow::ensure!(
                            exclude != Some(detected.interface.as_str()),
                            "TUN cannot be its own egress"
                        );
                        egress.resolved_interface = Some(detected.interface.clone());
                        egress.resolved_friendly_name =
                            astra_platform::egress_os::friendly_interface_name(
                                &detected.interface,
                            );
                    }
                    if matches!(egress.gateway, GatewayMode::Auto) {
                        egress.resolved_gateway = detected.gateway;
                    }
                    if matches!(egress.gateway6, GatewayMode::Auto) {
                        egress.resolved_gateway6 = detected.gateway6;
                    }
                }
                Err(error) => {
                    if tun_enabled {
                        return Err(error);
                    }
                }
            }
            Ok(table)
        }
    }
}

pub(crate) fn to_status(egress: &EgressConfig, tun_enabled: bool) -> EgressStatus {
    EgressStatus {
        mode: egress.interface.mode_str().to_owned(),
        configured_interface: egress.interface.as_named().map(str::to_owned),
        interface: egress
            .effective_interface(tun_enabled)
            .map(str::to_owned),
        friendly_name: egress.resolved_friendly_name.clone(),
        gateway: egress.effective_gateway4().map(|ip| ip.to_string()),
        gateway6: egress.effective_gateway6().map(|ip| ip.to_string()),
    }
}

pub(crate) fn cache_egress(
    path: &std::path::Path,
    egress: &EgressConfig,
    tun_enabled: bool,
) -> Result<()> {
    use std::io::Write;
    let cache = astra_platform::storage::runtime_path(path, "egress")?;
    astra_platform::storage::prepare_parent(&cache)?;
    let temporary = cache.with_file_name(format!(".astra-egress-{}.tmp", uuid::Uuid::new_v4()));
    let status = to_status(egress, tun_enabled);
    let text = serde_json::to_vec_pretty(&serde_json::json!({
        "version": 2,
        "mode": status.mode,
        "configured_interface": status.configured_interface,
        "interface": status.interface,
        "friendly_name": status.friendly_name,
        "gateway": status.gateway,
        "gateway6": status.gateway6,
        "auto_interface": egress.detects_interface(tun_enabled),
        "auto_gateway": matches!(egress.gateway, GatewayMode::Auto),
    }))?;
    let result = (|| -> Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        astra_platform::platform::adopt_owner(&temporary)?;
        file.write_all(&text)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, &cache)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

pub use astra_platform::egress_os::{bind_interface, scoped_destination};

pub async fn connect(
    target: &astra_model::Target,
    interface: Option<&str>,
) -> Result<tokio::net::TcpStream> {
    connect_inner(target, interface, false).await
}

pub(crate) async fn connect_bound(
    target: &astra_model::Target,
    interface: &str,
) -> Result<tokio::net::TcpStream> {
    connect_inner(target, Some(interface), true).await
}

async fn connect_inner(
    target: &astra_model::Target,
    interface: Option<&str>,
    strict: bool,
) -> Result<tokio::net::TcpStream> {
    let addresses = meow_common::resolve_host_all(&target.host, target.port).await?;
    let mut last: Option<anyhow::Error> = None;
    for address in addresses {
        let attempt: Result<tokio::net::TcpStream> = async {
            let address = scoped_destination(address, interface)?;
            let socket = if address.is_ipv4() {
                tokio::net::TcpSocket::new_v4()?
            } else {
                tokio::net::TcpSocket::new_v6()?
            };
            bind_interface(
                &socket,
                interface.filter(|_| strict || !address.ip().is_loopback()),
                address.is_ipv4(),
            )?;
            #[cfg(windows)]
            meow_common::apply_windows_tcp_setup(&socket)?;
            let stream = socket.connect(address).await?;
            stream.set_nodelay(true)?;
            Ok(stream)
        }
        .await;
        match attempt {
            Ok(stream) => return Ok(stream),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no egress addresses")))
}

#[cfg(test)]
#[path = "../test/platform_egress_test.rs"]
mod tests;
