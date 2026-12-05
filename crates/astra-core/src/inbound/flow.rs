use crate::proxy::traffic::FlowMetadata;
use crate::routing::{Query, RouteDecision};
use crate::{
    proxy::session::{Binding, Session},
    App,
};
use anyhow::{bail, Result};
use astra_model::{Inbound, Network, ProcessInfo, RouteAction, Target};
use std::net::SocketAddr;

fn loopback_target(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']);
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => {
            let ip = ip.to_canonical();
            ip.is_loopback() || ip.is_unspecified()
        }
        Err(_) => {
            let host = host.trim_end_matches('.').to_ascii_lowercase();
            host == "localhost" || host.ends_with(".localhost")
        }
    }
}

/// Metadata from the accepting socket. An explicit listener's local address is
/// useful for process lookup but is never the application's requested address.
pub(crate) struct Flow<'a> {
    original: &'a Target,
    inbound: Inbound,
    network: Network,
    source: Option<SocketAddr>,
    local: Option<SocketAddr>,
    source_pid: Option<u32>,
}

pub(crate) enum FlowPolicy {
    Requested,
    /// Packet/transparent ingress may recover a routing name for a real IP.
    RecoverName(Option<String>),
    Bound(Binding),
}

impl<'a> Flow<'a> {
    pub(crate) fn new(
        original: &'a Target,
        inbound: Inbound,
        network: Network,
        source: Option<SocketAddr>,
        local: Option<SocketAddr>,
    ) -> Self {
        Self {
            original,
            inbound,
            network,
            source,
            local,
            source_pid: None,
        }
    }

    pub(crate) fn with_source_pid(mut self, pid: u32) -> Self {
        self.source_pid = Some(pid);
        self
    }

    async fn owner(&self) -> Option<ProcessInfo> {
        if let Some(pid) = self.source_pid {
            if let Some(info) = crate::platform::process_info_by_pid(pid).await {
                return Some(info);
            }
        }
        if let (Some(source), Some(local)) = (self.source, self.local) {
            return crate::platform::process::lookup(self.network, source, local).await;
        }
        None
    }

    fn decision(
        &self,
        app: &App,
        target: &Target,
        process: Option<&ProcessInfo>,
    ) -> Result<RouteDecision> {
        let explicit = matches!(
            self.inbound,
            Inbound::Socks5 | Inbound::HttpConnect | Inbound::Mixed
        );
        if self.inbound == Inbound::Tun
            && process
                .as_ref()
                .is_some_and(|p| crate::platform::process::own_process(p.pid))
        {
            bail!("TUN recaptured a proxy-core connection; check tun.interface and outbound bypass routes");
        }
        let destination_ip = if explicit {
            self.original.host.parse().ok()
        } else {
            self.local.map(|s| s.ip())
        }
        .filter(|ip| !app.synthetic_ip(*ip));
        let query = Query {
            target,
            inbound: self.inbound,
            network: self.network,
            process,
            destination_ip,
        };
        app.rules
            .decide_detailed(app.overrides.load().mode, app.cache.as_ref(), query)
    }

    pub(crate) async fn plan(self, app: &App, policy: FlowPolicy) -> Result<Session> {
        let operation =
            astra_model::observe::operation!("routing.ingress", "入站路由请求（含进程查找）");
        let result = self.plan_inner(app, policy).await;
        operation.finish(result.is_ok());
        result
    }

    async fn plan_inner(self, app: &App, policy: FlowPolicy) -> Result<Session> {
        let original_ip = self.original.host.parse::<std::net::IpAddr>().ok();
        let fake_ip = original_ip.filter(|ip| app.synthetic_ip(*ip));
        let (target, routing_target, binding) = match policy {
            FlowPolicy::RecoverName(hostname) => {
                let (route, dial) = super::target::select(app, self.original, hostname)?;
                (dial, Some(route), None)
            }
            FlowPolicy::Requested => (app.restore_fake_target(self.original)?, None, None),
            FlowPolicy::Bound(binding) => {
                (app.restore_fake_target(self.original)?, None, Some(binding))
            }
        };
        let mapped = routing_target
            .as_ref()
            .is_some_and(|route| route.host != self.original.host);
        let strict_interface = matches!(binding, Some(Binding::Interface { .. }));
        let route = routing_target.as_ref().unwrap_or(&target);
        let original_domain = if route.host.parse::<std::net::IpAddr>().is_err() {
            Some(route.host.clone())
        } else {
            None
        };
        let real_destination = if fake_ip.is_some() {
            Some(format!("{}:{}", target.host, target.port))
        } else if original_ip.is_some() {
            Some(format!("{}:{}", self.original.host, self.original.port))
        } else {
            Some(format!("{}:{}", target.host, target.port))
        };
        let explicit = matches!(
            self.inbound,
            Inbound::Socks5 | Inbound::HttpConnect | Inbound::Mixed
        );
        let local_service = explicit
            && self
                .source
                .is_some_and(|s| !s.ip().to_canonical().is_loopback())
            && loopback_target(&route.host);
        let process = if local_service {
            None
        } else {
            self.owner().await
        };
        let has_binding = binding.is_some();
        let mut route_decision: Option<RouteDecision> = None;
        let (action, lease) = if local_service {
            astra_model::observe::counter!("routing.block", "路由：拦截决策").add(1);
            (RouteAction::Block, app.groups.sessions.lease(&[]))
        } else if let Some(binding) = binding {
            app.resolve_binding(binding).await?
        } else {
            let decision = self.decision(app, route, process.as_ref())?;
            let action = decision.action.clone();
            route_decision = Some(decision);
            if explicit && self.network == Network::Tcp && action == RouteAction::Block {
                (action, app.groups.sessions.lease(&[]))
            } else {
                app.resolve_session(&action).await?
            }
        };
        let metadata = FlowMetadata {
            process,
            fake_ip,
            real_destination,
            original_domain,
            rule_number: route_decision.as_ref().and_then(|d| d.rule_number),
            rule_summary: route_decision
                .as_ref()
                .and_then(|d| d.rule_summary.clone())
                .or_else(|| {
                    if strict_interface || has_binding {
                        Some("process_binding".into())
                    } else {
                        None
                    }
                }),
            source_condition: route_decision
                .as_ref()
                .and_then(|d| d.source_condition.clone()),
            rule_revision: route_decision.as_ref().and_then(|d| d.rule_revision),
            expanded_index: route_decision.as_ref().and_then(|d| d.expanded_index),
        };
        Ok(Session {
            target,
            mapped,
            action,
            lease,
            inbound: self.inbound,
            source: self.source,
            strict_interface,
            metadata,
        })
    }
}
