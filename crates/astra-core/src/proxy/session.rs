//! A selected outbound and group lease are held for the lifetime of a flow.
use super::group_sessions::Lease;
use crate::{egress, native, outbound, proxy, App};
use anyhow::{bail, Context, Result};
pub(crate) use astra_model::config::proxy::ProcessEgress as Binding;
use astra_model::{Inbound, Network, RouteAction, Target};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::time::timeout;

pub(crate) struct Session {
    pub(crate) action: RouteAction,
    pub(crate) target: Target,
    pub(crate) mapped: bool,
    pub(crate) lease: Lease,
    pub(crate) inbound: Inbound,
    pub(crate) source: Option<SocketAddr>,
    pub(crate) strict_interface: bool,
    pub(crate) metadata: proxy::traffic::FlowMetadata,
}

impl Session {
    pub(crate) async fn connect_tcp(self, app: &App) -> Result<outbound::Stream> {
        let Self {
            target,
            action: resolved,
            lease,
            inbound,
            source,
            strict_interface,
            metadata,
            ..
        } = self;
        let target = &target;
        let traffic = proxy::traffic::Traffic::new_with_metadata(
            &app.metrics,
            source,
            target,
            inbound,
            Network::Tcp,
            &resolved,
            metadata,
        );
        if let Some(traffic) = &traffic {
            traffic.set_path(app.describe_chain(&resolved, &lease));
        }
        let connected = tokio::select! {
            biased;
            _ = lease.cancelled() => Err(anyhow::anyhow!("proxy group switched during connection")),
            _ = proxy::traffic::Traffic::cancelled(&traffic) => Err(anyhow::anyhow!("connection closed by user")),
            result = async {
                if strict_interface {
                    let interface = lease.1.as_deref().context("missing bound interface")?;
                    let socket = timeout(Duration::from_secs(app.config.connect_timeout_secs), egress::connect_bound(target, interface)).await??;
                    Ok(Box::new(socket) as outbound::Stream)
                } else {
                    app.connect_planned(target, &resolved, &lease).await
                }
            } => result,
        };
        match connected {
            Ok(inner) => {
                let inner = lease.wrap(inner);
                if let Some(traffic) = &traffic {
                    traffic.connected();
                } else {
                    return Ok(inner);
                }
                Ok(Box::new(proxy::traffic::Stream::new(inner, traffic)))
            }
            Err(error) => {
                if let Some(traffic) = &traffic {
                    traffic.failed(&error);
                }
                Err(error)
            }
        }
    }

    pub(crate) async fn open_udp(self, app: &App) -> Result<proxy::udp::PacketConnection> {
        let source = self.source.unwrap_or(SocketAddr::from(([0, 0, 0, 0], 0)));
        proxy::udp::open_planned(
            app,
            &self.target,
            self.inbound,
            source,
            self.action,
            self.lease,
            self.metadata,
        )
        .await
    }
}

impl App {
    pub(crate) async fn resolve_binding(&self, binding: Binding) -> Result<(RouteAction, Lease)> {
        let app = self;
        match binding {
            Binding::Block => bail!("process binding blocks this connection"),
            Binding::Proxy { tag } => app.resolve_session(&RouteAction::Proxy(tag)).await,
            Binding::Direct => Ok((RouteAction::Direct, app.groups.sessions.lease(&[]))),
            Binding::Interface { name } => {
                anyhow::ensure!(
                    !name.trim().is_empty() && !name.chars().any(char::is_control),
                    "invalid bound interface"
                );
                let mut lease = app.groups.sessions.lease(&[]);
                lease.1 = Some(name);
                Ok((RouteAction::Direct, lease))
            }
        }
    }
}

async fn optional_timeout<F: std::future::Future>(
    limit: Option<Duration>,
    future: F,
) -> std::result::Result<F::Output, tokio::time::error::Elapsed> {
    match limit {
        Some(limit) => timeout(limit, future).await,
        None => Ok(future.await),
    }
}

impl App {
    pub async fn connect(&self, target: &Target, action: &RouteAction) -> Result<outbound::Stream> {
        self.connect_with_timeout(
            target,
            action,
            Some(Duration::from_secs(self.config.connect_timeout_secs)),
        )
        .await
    }
    // Diagnostics own their end-to-end deadline; None avoids racing nested timers.
    pub(crate) async fn connect_with_timeout(
        &self,
        target: &Target,
        action: &RouteAction,
        connect_timeout: Option<Duration>,
    ) -> Result<outbound::Stream> {
        let restored = self.restore_fake_target(target)?;
        let target = &restored;
        let (resolved, lease) =
            optional_timeout(connect_timeout, self.groups.resolve_session(self, action))
                .await
                .context("proxy group selection timed out")??;
        let inner = tokio::select! {
            biased;
            _ = lease.cancelled() => bail!("proxy group switched during connection"),
            result = self.connect_planned_with_timeout(target, &resolved, &lease, connect_timeout) => result?,
        };
        Ok(lease.wrap(inner))
    }
    pub(crate) async fn resolve_session(
        &self,
        action: &RouteAction,
    ) -> Result<(RouteAction, proxy::group_sessions::Lease)> {
        timeout(
            Duration::from_secs(self.config.connect_timeout_secs),
            self.groups.resolve_session(self, action),
        )
        .await
        .context("proxy group selection timed out")?
    }
    pub(crate) async fn resolve_action(&self, action: &RouteAction) -> Result<RouteAction> {
        timeout(
            Duration::from_secs(self.config.connect_timeout_secs),
            self.groups.resolve(self, action),
        )
        .await
        .context("proxy group selection timed out; health checks are still running")?
    }
    pub(crate) fn native_for(&self, interface: Option<&str>) -> Arc<native::Registry> {
        let Some(name) = interface else {
            return self.native.clone();
        };
        if let Some(existing) = self.native_interfaces.get(name) {
            return existing;
        }
        match self.native_interfaces.try_get_with(name.to_owned(), || {
            native::compile(&self.config.outbounds, &self.chain_base).map(Arc::new)
        }) {
            Ok(compiled) => compiled,
            Err(_) => self.native.clone(),
        }
    }

    pub(crate) fn resolve_outbound_interface(&self, group_iface: Option<&str>) -> (Option<String>, bool) {
        let tun_enabled = self.config.tun.is_some();
        if let Some(raw) = group_iface {
            let trimmed = raw.trim();
            if trimmed.eq_ignore_ascii_case("auto") {
                return (self.config.egress.resolved_interface.clone(), false);
            }
            if trimmed.eq_ignore_ascii_case("system") {
                return if tun_enabled {
                    (self.config.egress.resolved_interface.clone(), false)
                } else {
                    (None, false)
                };
            }
            let resolved = astra_platform::egress_os::resolve_interface_name(trimmed)
                .unwrap_or_else(|_| trimmed.to_owned());
            return (Some(resolved), true);
        }
        let explicit = matches!(
            self.config.egress.interface,
            astra_model::config::proxy::InterfaceMode::Named(_)
        );
        let iface = self
            .config
            .egress
            .effective_interface(tun_enabled)
            .map(str::to_owned);
        (iface, explicit)
    }

    pub(crate) fn direct_interface_for(
        &self,
        ip: std::net::IpAddr,
        fallback: Option<&str>,
        explicit_pin: bool,
    ) -> Option<String> {
        if ip.is_loopback() {
            return None;
        }
        if explicit_pin {
            return fallback.map(str::to_owned);
        }
        if let Some(subnet_iface) = self.direct_routes.load().lookup(ip) {
            return Some(subnet_iface.to_owned());
        }
        fallback.map(str::to_owned)
    }
    pub(crate) fn describe_chain(
        &self,
        action: &RouteAction,
        lease: &proxy::group_sessions::Lease,
    ) -> astra_model::runtime::ChainPath {
        astra_model::runtime::ChainPath {
            hops: lease
                .3
                .iter()
                .map(|tag| astra_model::runtime::ChainHop {
                    name: tag.clone(),
                    protocol: self.outbounds[tag].protocol_name().into(),
                })
                .collect(),
            groups: lease.4.clone(),
            status: match action {
                RouteAction::Direct => "direct",
                RouteAction::Block => "blocked",
                _ => "proxy",
            }
            .into(),
            issue: None,
        }
    }
    #[cfg(test)]
    pub(crate) fn chain_telemetry(&self) -> astra_model::runtime::ChainTelemetry {
        self.scoped_chains(true, true)
    }
    pub(crate) fn scoped_chains(
        &self,
        paths: bool,
        groups: bool,
    ) -> astra_model::runtime::ChainTelemetry {
        let connections = if paths {
            self.metrics.chain_paths()
        } else {
            Default::default()
        };
        if !groups {
            return astra_model::runtime::ChainTelemetry {
                connections,
                ..Default::default()
            };
        }
        let previews = self
            .config
            .proxy_groups
            .keys()
            .take(128)
            .map(|name| {
                let path = match self
                    .groups
                    .plan(self, &RouteAction::Proxy(name.clone()), false)
                {
                    Ok((action, lease)) => self.describe_chain(&action, &lease),
                    Err(error) => astra_model::runtime::ChainPath {
                        status: "unresolved".into(),
                        issue: Some(error.to_string()),
                        ..Default::default()
                    },
                };
                (name.clone(), path)
            })
            .collect();
        astra_model::runtime::ChainTelemetry {
            connections,
            previews,
        }
    }
    pub(crate) fn chain_adapter(
        &self,
        nodes: &[String],
        interface: Option<&str>,
        epochs: Vec<(String, u64)>,
    ) -> Result<Arc<native::NativeOutbound>> {
        let first = nodes.first().context("empty proxy chain")?;
        let key = (nodes.to_vec(), interface.map(str::to_owned), epochs);
        if let Some(adapter) = self.chain_cache.get(&key) {
            return Ok(adapter);
        }
        let mut adapter = self
            .native_for(interface)
            .get(first)
            .with_context(|| format!("undefined outbound {first}"))?
            .clone();
        for (index, tag) in nodes.iter().enumerate().skip(1) {
            adapter = Arc::new(
                native::compile_one(
                    &self.outbounds[tag],
                    &self.chain_base,
                    Arc::new(astra_protocols::chain::PrefixDialer(
                        adapter,
                        nodes[index - 1].clone(),
                    )),
                )
                .with_context(|| format!("chain hop {} ({tag})", index + 1))?,
            );
        }
        self.chain_cache.insert(key, adapter.clone());
        Ok(adapter)
    }
    pub(crate) async fn connect_planned(
        &self,
        target: &Target,
        action: &RouteAction,
        lease: &proxy::group_sessions::Lease,
    ) -> Result<outbound::Stream> {
        self.connect_planned_with_timeout(
            target,
            action,
            lease,
            Some(Duration::from_secs(self.config.connect_timeout_secs)),
        )
        .await
    }
    async fn connect_planned_with_timeout(
        &self,
        target: &Target,
        action: &RouteAction,
        lease: &proxy::group_sessions::Lease,
        connect_timeout: Option<Duration>,
    ) -> Result<outbound::Stream> {
        let (interface, explicit_pin) = self.resolve_outbound_interface(lease.1.as_deref());
        let interface = interface.as_deref();
        meow_common::outbound_iface::with_outbound_interface(interface, async {
            if matches!(action, RouteAction::Proxy(_)) {
                let adapter = self.chain_adapter(&lease.3, interface, lease.epochs())?;
                return optional_timeout(connect_timeout, native::connect(&adapter, target))
                    .await
                    .context("chain connection timeout")?
                    .with_context(|| format!("proxy chain {}", lease.3.join(" -> ")));
            }
            self.connect_resolved_inner(target, action, interface, explicit_pin, connect_timeout)
                .await
        })
        .await?
    }
    pub(crate) async fn connect_resolved_on(
        &self,
        target: &Target,
        action: &RouteAction,
        interface: Option<&str>,
    ) -> Result<outbound::Stream> {
        let (resolved, mut lease) = self.groups.plan(self, action, true)?;
        if interface.is_some() {
            lease.1 = interface.map(str::to_owned);
        }
        self.connect_planned(target, &resolved, &lease).await
    }
    async fn connect_resolved_inner(
        &self,
        target: &Target,
        action: &RouteAction,
        interface: Option<&str>,
        explicit_pin: bool,
        connect_timeout: Option<Duration>,
    ) -> Result<outbound::Stream> {
        if *action == RouteAction::Direct
            && (interface.is_some() || self.config.tun.is_some() || self.resolver().is_some())
        {
            return optional_timeout(connect_timeout, async {
                let mut last = None;
                for address in self.lookup_real(&target.host, target.port).await? {
                    let direct_iface =
                        self.direct_interface_for(address.ip(), interface, explicit_pin);
                    let literal = Target {
                        host: address.ip().to_string(),
                        port: address.port(),
                    };
                    match egress::connect(&literal, direct_iface.as_deref()).await {
                        Ok(stream) => return Ok(stream),
                        Err(error) => last = Some(error),
                    }
                }
                Err(last
                    .unwrap_or_else(|| anyhow::anyhow!("direct DNS lookup returned no addresses")))
            })
            .await
            .context("direct egress timeout")?
            .map(|stream| Box::new(stream) as outbound::Stream);
        }
        if let RouteAction::Proxy(tag) = action {
            if let Some(adapter) = self.native_for(interface).get(tag) {
                return optional_timeout(connect_timeout, native::connect(adapter, target))
                    .await
                    .context("outbound connection timeout")?;
            }
        }
        let selected = match action {
            RouteAction::Direct => None,
            RouteAction::Block => bail!("blocked"),
            RouteAction::Proxy(tag) => Some(
                self.outbounds
                    .get(tag)
                    .with_context(|| format!("undefined outbound tag {tag}"))?,
            ),
        };
        optional_timeout(connect_timeout, outbound::open(target, selected))
            .await
            .context("outbound connection timeout")?
    }
}
