use anyhow::{bail, ensure, Result};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

pub use astra_model::config::proxy::{SystemProxy, Transparent, Tun};

/// An unspecified bind address serves loopback too, but must never be written
/// into OS proxy settings as the destination address.
fn local_proxy_address(listener: &str) -> Result<SocketAddr> {
    let mut address: SocketAddr = listener.parse()?;
    match address.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => address.set_ip(Ipv4Addr::LOCALHOST.into()),
        IpAddr::V6(ip) if ip.is_unspecified() => address.set_ip(Ipv6Addr::LOCALHOST.into()),
        _ => {}
    }
    ensure!(address.ip().is_loopback() && address.port() != 0,
        "system proxy listener {listener} must bind a loopback IP or all interfaces and use a nonzero port");
    Ok(address)
}

pub(crate) fn system_proxy_address(config: &crate::config::ProxyConfig) -> Result<SocketAddr> {
    let (http, socks) = system_proxy_addresses(config)?;
    http.or(socks)
        .ok_or_else(|| anyhow::anyhow!("system_proxy requires a mixed, HTTP or SOCKS5 listener"))
}

/// Mixed is preferred for every protocol; dedicated listeners are fallbacks.
pub(crate) fn system_proxy_addresses(
    config: &crate::config::ProxyConfig,
) -> Result<(Option<SocketAddr>, Option<SocketAddr>)> {
    let http = config.mixed_listen.as_ref().or(config.http_listen.as_ref());
    let socks = config
        .mixed_listen
        .as_ref()
        .or(config.socks5_listen.as_ref());
    Ok((
        http.map(|v| local_proxy_address(v)).transpose()?,
        socks.map(|v| local_proxy_address(v)).transpose()?,
    ))
}

/// Tables contain fixed network parameters, never on/off state. Defaults are
/// created in memory when the user enables a mode through runtime control.
pub(crate) fn runtime_modes(
    config: &mut crate::config::ProxyConfig,
    state: &astra_model::runtime::Overrides,
) {
    if state.system_proxy == Some(true) {
        config.system_proxy.get_or_insert_with(SystemProxy::default);
    } else {
        config.system_proxy = None;
    }
    if state.tun == Some(true) {
        config.tun.get_or_insert_with(Tun::default);
    } else {
        config.tun = None;
    }
}

pub fn validate(config: &crate::config::ProxyConfig) -> Result<()> {
    config.validate_modes_structure()?;
    if let Some(tun) = &config.tun {
        ensure!(
            cfg!(any(target_os = "linux", target_os = "macos", windows)),
            "TUN is supported on Linux/macOS/Windows"
        );
        #[cfg(not(windows))]
        let _ = tun;
        #[cfg(windows)]
        {
            ensure!(
                !tun.routes.iter().any(|v| v.contains(':')) || tun.ipv6_address.is_some(),
                "Windows IPv6 TUN routes require tun.ipv6_address"
            );
            ensure!(tun.routes.iter().all(|v| v.parse::<ipnet::IpNet>().is_ok_and(|net| net.prefix_len() != 0)), "Use split default routes (0.0.0.0/1, 128.0.0.0/1 or ::/1, 8000::/1) on Windows to retain the physical default route");
            use astra_model::config::proxy::GatewayMode;
            let pending4 = matches!(config.egress.gateway, GatewayMode::Auto)
                && config.egress.effective_interface(true).is_none();
            let pending6 = matches!(config.egress.gateway6, GatewayMode::Auto)
                && config.egress.effective_interface(true).is_none();
            for cidr in &tun.bypass {
                if cidr.contains(':') {
                    ensure!(
                        config.egress.effective_gateway6().is_some()
                            || pending6
                            || matches!(config.egress.gateway6, GatewayMode::None),
                        "IPv6 TUN bypass requires an IPv6 egress.gateway6"
                    );
                } else {
                    ensure!(
                        config.egress.effective_gateway4().is_some()
                            || pending4
                            || matches!(config.egress.gateway, GatewayMode::None),
                        "IPv4 TUN bypass requires an IPv4 egress.gateway"
                    );
                }
            }
        }
    }
    if config.tproxy.is_some() || config.redirect.is_some() {
        ensure!(
            cfg!(target_os = "linux"),
            "TPROXY/REDIRECT require Linux; use TUN on macOS/Windows"
        );
    }
    if let Some(system_proxy) = &config.system_proxy {
        system_proxy_address(config)?;
        if !cfg!(any(target_os = "macos", target_os = "linux", windows)) {
            bail!("system_proxy unsupported on this OS");
        }
        if !cfg!(target_os = "macos") {
            ensure!(
                system_proxy.services.is_empty(),
                "system_proxy.services is macOS-only"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../test/platform_mode_config_test.rs"]
mod tests;

#[cfg(test)]
#[path = "../test/platform_mode_config_runtime_mode_test.rs"]
mod runtime_mode_tests;
