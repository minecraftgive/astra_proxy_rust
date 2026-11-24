//! DNS integration: resolver policy stays in astra-dns; only egress and listener
//! lifetime live here. OS socket binding is delegated to platform::egress.
mod server;
#[cfg(test)]
#[path = "../test/dns_test.rs"]
mod tests;
mod upstream;
use crate::App;
use anyhow::Result;
use astra_dns::LookupScope;
use astra_model::{Inbound, RouteAction, Target};
pub(crate) use server::tcp;
pub(crate) use server::{Guard, Prepared};
use std::{future::Future, net::IpAddr, pin::Pin};
pub(crate) use upstream::{framed, tls_connector};

type DnsRoute = (RouteAction, crate::proxy::group_sessions::Lease);
struct Transport<'a>(&'a App, Option<DnsRoute>);
impl astra_dns::Transport for Transport<'_> {
    fn exchange<'a>(
        &'a self,
        upstream: &'a astra_dns::Upstream,
        query: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send + 'a>> {
        Box::pin(upstream::exchange(self.0, upstream, query, self.1.as_ref()))
    }
}
pub(crate) fn lookup_resolver(
    service: bool,
    config: Option<&astra_dns::Config>,
) -> Result<Option<astra_dns::Resolver>> {
    if service {
        return Ok(None);
    }
    let mut config = config.cloned().unwrap_or_default();
    config.enable = true;
    config.listen.clear();
    config.hijack = false;
    config.fake_ip = false;
    astra_dns::Resolver::new(config).map(Some)
}

/// `localhost` names never leave the machine (RFC 6761).
fn loopback(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "localhost" || host.ends_with(".localhost")
}

/// Process-wide hostname hook for vendored protocol adapters. Every node
/// server hostname resolved by meow/astra-protocols comes through here.
pub(crate) struct HostHook(pub Box<dyn Fn() -> Option<std::sync::Arc<App>> + Send + Sync>);
/// Registration belongs to the runtime, including startup-error paths.
pub(crate) struct HostResolverGuard;
impl HostResolverGuard {
    pub(crate) fn install(
        get: impl Fn() -> Option<std::sync::Arc<App>> + Send + Sync + 'static,
    ) -> Self {
        meow_common::set_host_resolver(std::sync::Arc::new(HostHook(Box::new(get))));
        Self
    }
}
impl Drop for HostResolverGuard {
    fn drop(&mut self) {
        meow_common::clear_host_resolver();
    }
}
impl HostHook {
    fn app(&self) -> std::io::Result<std::sync::Arc<App>> {
        (self.0)().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotConnected, "proxy core stopped")
        })
    }
    fn addresses(result: Result<Vec<std::net::SocketAddr>>) -> std::io::Result<Vec<IpAddr>> {
        result
            .map(|addresses| addresses.into_iter().map(|a| a.ip()).collect())
            .map_err(|error| std::io::Error::other(format!("{error:#}")))
    }
}
#[async_trait::async_trait]
impl meow_common::HostResolver for HostHook {
    async fn resolve(&self, host: &str) -> std::io::Result<IpAddr> {
        self.resolve_all(host)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("no address for {host}"),
                )
            })
    }
    async fn resolve_all(&self, host: &str) -> std::io::Result<Vec<IpAddr>> {
        let app = self.app()?;
        Self::addresses(app.lookup_real(host, 0).await)
    }
    async fn resolve_all_nested(&self, host: &str) -> Option<std::io::Result<Vec<IpAddr>>> {
        let app = match self.app() {
            Ok(app) => app,
            Err(error) => return Some(Err(error)),
        };
        app.resolver()?;
        Some(Self::addresses(
            app.lookup_with(host, 0, LookupScope::Endpoint).await,
        ))
    }
}
impl App {
    pub(crate) fn synthetic_ip(&self, ip: IpAddr) -> bool {
        matches!(ip, IpAddr::V4(address) if astra_model::config::dns::BENCHMARK_NET.contains(&address))
            || self.dns.as_ref().is_some_and(|dns| dns.is_fake(ip))
    }
    pub(crate) fn restore_fake_target(&self, target: &Target) -> Result<Target> {
        if let Ok(ip) = target.host.parse::<IpAddr>() {
            if self.synthetic_ip(ip) {
                let domain=self.dns.as_ref().map(|dns|dns.restore(ip)).transpose()?.flatten()
                    .ok_or_else(||anyhow::anyhow!("unmapped Fake IP {ip}; refresh application DNS and check for another proxy using a different Fake IP mapping"))?;
                return Ok(Target {
                    host: domain,
                    port: target.port,
                });
            }
        }
        Ok(target.clone())
    }
    pub(crate) fn restore_target(&self, target: &Target) -> Result<Target> {
        if target.host.parse().is_ok_and(|ip| self.synthetic_ip(ip)) {
            return self.restore_fake_target(target);
        }
        let mut restored = target.clone();
        if let (Some(dns), Ok(ip)) = (&self.dns, target.host.parse::<IpAddr>()) {
            if let Some(domain) = dns.restore(ip)? {
                restored.host = domain;
            }
        }
        Ok(restored)
    }
    /// The resolver answering this process's own lookups: the DNS service
    /// when enabled, else the lookup-only encrypted resolver.
    pub(crate) fn resolver(&self) -> Option<&astra_dns::Resolver> {
        self.dns.as_ref().or(self.lookup_dns.as_ref())
    }
    pub(crate) async fn lookup_real(
        &self,
        host: &str,
        port: u16,
    ) -> Result<Vec<std::net::SocketAddr>> {
        let scope = if self
            .proxy_domains
            .contains(&host.trim_end_matches('.').to_ascii_lowercase())
        {
            LookupScope::Endpoint
        } else {
            LookupScope::Direct
        };
        self.lookup_with(host, port, scope).await
    }
    pub(crate) async fn lookup_with(
        &self,
        host: &str,
        port: u16,
        scope: LookupScope,
    ) -> Result<Vec<std::net::SocketAddr>> {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(vec![std::net::SocketAddr::new(ip, port)]);
        }
        if loopback(host) {
            return Ok(vec![
                std::net::SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), port),
                std::net::SocketAddr::new(std::net::Ipv6Addr::LOCALHOST.into(), port),
            ]);
        }
        let Some(dns) = self.resolver() else {
            return Ok(tokio::net::lookup_host((host, port)).await?.collect());
        };
        if scope != LookupScope::Endpoint
            && !dns.config.plaintext_bypass
            && dns.config.plaintext_allowed(host)
            && !dns.config.has_policy(host)
        {
            if let Some(local) = dns.lookup_magic(host) {
                return Ok(local?
                    .into_iter()
                    .map(|ip| std::net::SocketAddr::new(ip, port))
                    .collect());
            }
            return Ok(tokio::net::lookup_host((host, port)).await?.collect());
        }
        let addresses = dns.lookup_with(host, &Transport(self, None), scope).await;
        Ok(addresses?
            .into_iter()
            .map(|ip| std::net::SocketAddr::new(ip, port))
            .collect())
    }
    pub(crate) async fn dns_answer(&self, raw: &[u8]) -> Result<Vec<u8>> {
        #[cfg(feature = "abandoned-hosted")]
        if let Some(host) = &self.hosted {
            return host.dns_answer(raw).await;
        }
        let dns = self
            .dns
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DNS service disabled"))?;
        dns.answer_routed(raw, |domain| async move {
            if self.proxy_domains.contains(&domain) {
                return Ok((LookupScope::Endpoint, Transport(self, None)));
            }
            if !dns.config.respect_rules {
                return Ok((LookupScope::Direct, Transport(self, None)));
            }
            let target = Target {
                host: domain,
                port: 443,
            };
            let action = self.policy_action(&target, Inbound::Tun, astra_model::Network::Tcp).await?;
            let route = self.resolve_session(&action).await?;
            let scope = match route.0 {
                RouteAction::Block => anyhow::bail!("DNS query blocked by route"),
                RouteAction::Direct => LookupScope::Direct,
                RouteAction::Proxy(_) => LookupScope::Proxy,
            };
            Ok((scope, Transport(self, Some(route))))
        })
        .await
    }
    pub(crate) fn intercept_dns(&self, destination: std::net::SocketAddr) -> bool {
        self.dns
            .as_ref()
            .is_some_and(|dns| dns.config.hijack && destination.port() == 53)
    }
}
