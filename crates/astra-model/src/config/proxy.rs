pub use super::protocol::OutboundConfig;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemProxy {
    /// macOS network service names; empty discovers all enabled services.
    #[serde(default)]
    pub services: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tun {
    pub name: Option<String>,
    #[serde(default = "address")]
    pub address: Ipv4Addr,
    pub ipv6_address: Option<Ipv6Addr>,
    #[serde(default = "ipv6_prefix")]
    pub ipv6_prefix: u8,
    #[serde(default = "prefix")]
    pub prefix: u8,
    #[serde(default = "mtu")]
    pub mtu: u16,
    /// Explicit CIDRs; empty leaves routing to the operator.
    #[serde(default)]
    pub routes: Vec<String>,
    /// Hosts/subnets routed through the original gateway (including proxy servers).
    #[serde(default)]
    pub bypass: Vec<String>,
    pub gateway: Option<IpAddr>,
    pub gateway6: Option<Ipv6Addr>,
    #[serde(default, deserialize_with = "super::optional_interface")]
    pub interface: Option<String>,
    /// None infers auto when no interface is supplied; an explicit interface
    /// remains a manual choice unless auto_interface=true is requested.
    pub auto_interface: Option<bool>,
    #[serde(default = "auto_gateway")]
    pub auto_gateway: bool,
    #[serde(default = "auto_gateway")]
    pub sniff: bool,
}
impl Default for Tun {
    fn default() -> Self {
        Self {
            name: None,
            address: address(),
            ipv6_address: None,
            ipv6_prefix: ipv6_prefix(),
            prefix: prefix(),
            mtu: mtu(),
            routes: vec!["0.0.0.0/1".into(), "128.0.0.0/1".into()],
            bypass: vec![],
            gateway: None,
            gateway6: None,
            interface: None,
            auto_interface: Some(true),
            auto_gateway: true,
            sniff: true,
        }
    }
}
fn auto_gateway() -> bool {
    true
}
fn address() -> Ipv4Addr {
    Ipv4Addr::new(198, 18, 0, 1)
}
fn prefix() -> u8 {
    30
}
fn ipv6_prefix() -> u8 {
    126
}
fn mtu() -> u16 {
    1500
}

/// Opt-in features that are not yet part of the supported surface.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Experimental {
    /// Journal system proxy, route and adapter changes and run a guardian that
    /// restores them if the core exits abruptly. Off: nothing is recorded and
    /// a crash leaves those settings as applied. Read at core startup.
    #[serde(default)]
    pub network_recovery: bool,
}
impl Experimental {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transparent {
    pub listen: SocketAddr,
}

impl Tun {
    pub fn detects_interface(&self) -> bool {
        self.interface.is_none() || self.auto_interface == Some(true)
    }
    pub fn gateway_for(&self, cidr: &str) -> Option<IpAddr> {
        if cidr.contains(':') {
            self.gateway6
                .map(IpAddr::V6)
                .or(self.gateway.filter(IpAddr::is_ipv6))
        } else {
            self.gateway.filter(IpAddr::is_ipv4)
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProcessEgress {
    Block,
    Direct,
    Interface { name: String },
    Proxy { tag: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProxyConfig {
    /// Absolute executable paths on the Windows host running this instance.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub process_bindings: BTreeMap<String, ProcessEgress>,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default)]
    pub standalone: bool,
    pub standalone_outbound: Option<String>,
    #[serde(default = "default_shutdown_timeout")]
    pub shutdown_timeout_secs: u64,
    pub socks5_listen: Option<String>,
    pub http_listen: Option<String>,
    pub mixed_listen: Option<String>,
    #[serde(default)]
    pub authentication: Vec<String>,
    #[serde(default)]
    pub lan_allowed_ips: Vec<ipnet::IpNet>,
    #[serde(default)]
    pub lan_disallowed_ips: Vec<ipnet::IpNet>,
    #[serde(default)]
    pub skip_auth_prefixes: Vec<ipnet::IpNet>,
    #[serde(default)]
    pub watch_config: bool,
    #[serde(default)]
    pub subscriptions: BTreeMap<String, super::subscription::Subscription>,
    pub system_proxy: Option<SystemProxy>,
    pub tun: Option<Tun>,
    pub dns: Option<super::dns::Config>,
    pub tproxy: Option<Transparent>,
    pub redirect: Option<Transparent>,
    #[serde(default = "default_connect_timeout")]
    pub connect_timeout_secs: u64,
    /// TCP/proxy handshake budget for node diagnostics and exit probes.
    #[serde(default = "default_diagnostic_connect_timeout")]
    pub diagnostic_connect_timeout_secs: u64,
    #[serde(default = "default_max_connections")]
    pub max_connections: usize,
    #[serde(default = "default_udp_flows")]
    pub max_udp_flows: usize,
    #[serde(default = "default_udp_targets")]
    pub udp_targets_per_association: usize,
    #[serde(default = "default_udp_idle")]
    pub udp_idle_timeout_secs: u64,
    #[serde(default = "default_cache_ttl")]
    pub decision_cache_ttl_secs: u64,
    #[serde(default)]
    pub outbounds: Vec<OutboundConfig>,
    #[serde(default)]
    pub proxy_groups: BTreeMap<String, crate::groups::Group>,
    #[serde(default, skip_serializing_if = "Experimental::is_default")]
    pub experimental: Experimental,
}
fn default_udp_flows() -> usize {
    512
}
fn default_udp_targets() -> usize {
    32
}
fn default_udp_idle() -> u64 {
    120
}
fn default_shutdown_timeout() -> u64 {
    // Client sessions are mostly long-lived keep-alive tunnels that would hold
    // the full window; a short grace period keeps quitting responsive.
    2
}
fn default_connect_timeout() -> u64 {
    8
}
fn default_diagnostic_connect_timeout() -> u64 {
    3
}
fn default_max_connections() -> usize {
    4096
}
fn default_cache_ttl() -> u64 {
    5
}

impl ProxyConfig {
    /// Leave two seconds after the connection budget for HTTPS/IP lookup.
    pub fn diagnostic_node_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.diagnostic_connect_timeout_secs + 2)
    }

    pub fn diagnostic_batch_timeout(&self) -> std::time::Duration {
        self.diagnostic_node_timeout()
            .max(std::time::Duration::from_secs(30))
    }

    /// These inbounds choose their route without asking the rule service.
    pub fn self_routed_inbounds(&self) -> bool {
        let dns_listener = self
            .dns
            .as_ref()
            .is_some_and(|dns| dns.enable && !dns.listen.is_empty());
        let dns_rules = self
            .dns
            .as_ref()
            .is_some_and(|dns| dns.enable && dns.respect_rules);
        self.socks5_listen.is_none()
            && self.http_listen.is_none()
            && self.mixed_listen.is_none()
            && self.tun.is_none()
            && self.tproxy.is_none()
            && self.redirect.is_none()
            && !dns_rules
            && (dns_listener || !self.process_bindings.is_empty())
    }
    /// Standalone never falls back to direct or chooses arbitrarily among nodes.
    pub fn standalone_tag(&self) -> Result<Option<String>> {
        if !self.standalone {
            if self.standalone_outbound.is_some() {
                bail!("standalone_outbound requires standalone = true");
            }
            return Ok(None);
        }
        if let Some(tag) = &self.standalone_outbound {
            if !self.outbounds.iter().any(|outbound| outbound.tag() == tag)
                && !self.proxy_groups.contains_key(tag)
            {
                bail!("standalone_outbound references undefined outbound: {tag}");
            }
            return Ok(Some(tag.clone()));
        }
        // Generated subscription groups all feed the default group. Their arrival
        // must not turn a previously valid standalone subscription into ambiguity.
        if !self.subscription_sources().is_empty() && self.proxy_groups.contains_key("PROXY") {
            return Ok(Some("PROXY".into()));
        }
        if self.outbounds.len() != 1 && !(self.outbounds.is_empty() && self.proxy_groups.len() == 1)
        {
            bail!(
                "standalone requires exactly one outbound or an explicit standalone_outbound tag"
            );
        }
        Ok(Some(if let Some(node) = self.outbounds.first() {
            node.tag().to_owned()
        } else {
            self.proxy_groups.keys().next().unwrap().clone()
        }))
    }

    pub fn subscription_sources(&self) -> BTreeMap<String, super::subscription::Subscription> {
        self.subscriptions.clone()
    }

    pub fn needs_routing(&self) -> bool {
        !self.standalone && !self.self_routed_inbounds()
    }
}

impl ProxyConfig {
    /// Pure structure/reference validation without routing. Does not read files, bind sockets or inspect the host.
    pub fn validate_structure(
        &self,
    ) -> Result<std::collections::HashMap<String, super::protocol::OutboundConfig>> {
        use super::protocol::OutboundConfig;
        use std::collections::HashMap;
        if let Some(dns) = &self.dns {
            dns.validate()?;
        }
        anyhow::ensure!(
            self.subscriptions.len() <= 32,
            "at most 32 subscriptions allowed"
        );
        for (name, subscription) in &self.subscriptions {
            anyhow::ensure!(
                !name.is_empty() && !name.chars().any(char::is_control) && name.len() <= 64,
                "invalid subscription name"
            );
            subscription.validate()?;
        }
        anyhow::ensure!(
            self.authentication.len() <= 64,
            "at most 64 inbound users are allowed"
        );
        anyhow::ensure!(
            self.lan_allowed_ips.len() <= 256
                && self.lan_disallowed_ips.len() <= 256
                && self.skip_auth_prefixes.len() <= 256,
            "inbound ACL limit is 256 prefixes per list"
        );
        let mut users = std::collections::HashSet::new();
        for credential in &self.authentication {
            let (user, password) = credential
                .split_once(':')
                .context("authentication entries require username:password")?;
            anyhow::ensure!(
                !user.is_empty()
                    && !password.is_empty()
                    && user.len() <= 255
                    && password.len() <= 255
                    && !credential.contains(['\r', '\n'])
                    && users.insert(user),
                "invalid or duplicate inbound credentials"
            );
        }
        self.validate_modes_structure()?;
        self.standalone_tag()?;
        if self.http_listen.is_none()
            && self.mixed_listen.is_none()
            && self.socks5_listen.is_none()
            && self.tun.is_none()
            && self.tproxy.is_none()
            && self.redirect.is_none()
            && self.process_bindings.is_empty()
            && !self
                .dns
                .as_ref()
                .is_some_and(|dns| dns.enable && !dns.listen.is_empty())
        {
            bail!("at least one inbound listener must be configured");
        }
        if self.max_connections == 0 || self.max_connections > u32::MAX as usize {
            bail!("invalid connection limits");
        }
        if self.connect_timeout_secs == 0 {
            bail!("timeouts must be positive");
        }
        anyhow::ensure!(
            (1..=crate::diagnostics::MAX_CONNECT_TIMEOUT_SECS)
                .contains(&self.diagnostic_connect_timeout_secs),
            "diagnostic_connect_timeout_secs must be between 1 and 60"
        );
        if self.max_udp_flows == 0
            || self.max_udp_flows > 65536
            || self.udp_targets_per_association == 0
            || self.udp_targets_per_association > self.max_udp_flows
            || self.udp_idle_timeout_secs == 0
        {
            bail!("invalid UDP limits");
        }
        let mut map = HashMap::new();
        for ob in &self.outbounds {
            match ob {
                OutboundConfig::Socks5 {
                    username, password, ..
                }
                | OutboundConfig::Http {
                    username, password, ..
                } => {
                    if username.is_some() != password.is_some() {
                        bail!("outbound {} requires both username and password", ob.tag());
                    }
                    if let (Some(user), Some(pass)) = (username, password) {
                        if user.is_empty()
                            || user.len() > 255
                            || pass.is_empty()
                            || pass.len() > 255
                        {
                            bail!("invalid credential length for outbound {}", ob.tag());
                        }
                    }
                }
                _ => {}
            }
            if ob.tag().is_empty() || map.insert(ob.tag().to_owned(), ob.clone()).is_some() {
                bail!("empty or duplicate outbound tag: {}", ob.tag());
            }
        }
        crate::groups::validate(&self.proxy_groups, &map.keys().cloned().collect())
            .map_err(anyhow::Error::msg)?;
        crate::chain::validate(&self.proxy_groups, &map)?;
        if !self.proxy_groups.is_empty() && map.keys().any(|tag| crate::groups::builtin(tag)) {
            bail!("outbound tags DIRECT and REJECT are reserved when using proxy groups");
        }
        anyhow::ensure!(
            self.process_bindings.len() <= 256,
            "too many process bindings"
        );
        let mut paths = std::collections::HashSet::new();
        for (path, egress) in &self.process_bindings {
            // Validate Windows paths even when the document editor runs on another OS.
            let dos = path.strip_prefix(r"\\?\").unwrap_or(path);
            let bytes = dos.as_bytes();
            let absolute = bytes.len() > 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'\\';
            anyhow::ensure!(
                absolute
                    && path.encode_utf16().count() < 32767
                    && !path.chars().any(char::is_control)
                    && !path.contains('/')
                    && dos[3..].split('\\').all(|p| !p.is_empty()
                        && !p.ends_with(['.', ' '])
                        && !p.contains([':', '*', '?', '"', '<', '>', '|']))
                    && paths.insert(dos.to_lowercase()),
                "invalid or duplicate absolute executable path: {path}"
            );
            match egress {
                ProcessEgress::Proxy { tag } => anyhow::ensure!(
                    map.contains_key(tag) || self.proxy_groups.contains_key(tag),
                    "unknown process binding outbound: {tag}"
                ),
                ProcessEgress::Interface { name } => anyhow::ensure!(
                    !name.trim().is_empty() && !name.chars().any(char::is_control),
                    "invalid process binding interface"
                ),
                _ => {}
            }
        }
        Ok(map)
    }

    /// Validate proxy structure paired with an external routing configuration when needed.
    pub fn validate_with_routing(
        &self,
        routing: Option<&super::routing::RoutingConfig>,
    ) -> Result<std::collections::HashMap<String, super::protocol::OutboundConfig>> {
        let map = self.validate_structure()?;
        if self.needs_routing() {
            let routing = routing.context(
                "routing configuration (<name>.routing.toml) is required unless standalone = true",
            )?;
            routing.validate_structure()?;
            routing.validate_actions(&self.outbounds, &self.proxy_groups)?;
        }
        Ok(map)
    }
}

impl ProxyConfig {
    /// Listener and TUN shape checks independent of target operating system.
    pub fn validate_modes_structure(&self) -> Result<()> {
        use anyhow::ensure;
        let mut listeners = std::collections::HashSet::new();
        for address in self
            .socks5_listen
            .iter()
            .chain(&self.http_listen)
            .chain(&self.mixed_listen)
        {
            ensure!(
                listeners.insert(address.clone()),
                "inbound listeners must use distinct addresses"
            );
            if let Ok(address) = address.parse::<SocketAddr>() {
                ensure!(address.port() != 0, "listener port must be nonzero");
            }
        }
        for settings in self.tproxy.iter().chain(&self.redirect) {
            ensure!(
                settings.listen.port() != 0,
                "transparent listener port must be nonzero"
            );
            ensure!(
                listeners.insert(settings.listen.to_string()),
                "inbound listeners must use distinct addresses"
            );
        }
        if let Some(tun) = &self.tun {
            ensure!(
                tun.prefix <= 32 && tun.ipv6_prefix <= 128 && (1280..=9000).contains(&tun.mtu),
                "invalid TUN prefix/MTU (1280..9000)"
            );
            for cidr in tun.routes.iter().chain(&tun.bypass) {
                let (ip, prefix) = cidr
                    .split_once('/')
                    .ok_or_else(|| anyhow::anyhow!("route requires CIDR: {cidr}"))?;
                let ip: IpAddr = ip.parse()?;
                let prefix: u8 = prefix.parse()?;
                ensure!(
                    prefix <= if ip.is_ipv4() { 32 } else { 128 },
                    "invalid route prefix"
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_proxy_json() -> serde_json::Value {
        serde_json::json!({
            "socks5_listen": "127.0.0.1:1080",
            "outbounds": [{
                "tag": "edge",
                "kind": "socks5",
                "server": "127.0.0.1:7890"
            }],
            "proxy_groups": {
                "PROXY": {
                    "mode": "select",
                    "include_all": true
                }
            }
        })
    }

    #[test]
    fn inline_routing_is_rejected_by_proxy_config() {
        let mut with_routing = minimal_proxy_json();
        with_routing["routing"] = serde_json::json!({
            "default_action": "direct",
            "rules": []
        });
        assert!(serde_json::from_value::<ProxyConfig>(with_routing).is_err());
    }

    #[test]
    fn missing_routing_is_rejected_unless_standalone_or_self_routed() {
        let base = minimal_proxy_json();
        let cfg: ProxyConfig = serde_json::from_value(base.clone()).unwrap();
        cfg.validate_structure().unwrap();
        let err = cfg.validate_with_routing(None).unwrap_err().to_string();
        assert!(
            err.contains("routing configuration (<name>.routing.toml) is required"),
            "{err}"
        );

        let mut standalone = base.clone();
        standalone["standalone"] = true.into();
        let cfg: ProxyConfig = serde_json::from_value(standalone).unwrap();
        cfg.validate_with_routing(None).unwrap();

        let self_routed: ProxyConfig = serde_json::from_value(serde_json::json!({
            "dns": {
                "enable": true,
                "listen": ["127.0.0.1:1053"]
            }
        }))
        .unwrap();
        self_routed.validate_with_routing(None).unwrap();
    }

    #[test]
    fn routing_actions_validate_outbound_and_group_targets() {
        let cfg: ProxyConfig = serde_json::from_value(minimal_proxy_json()).unwrap();
        let ok: super::super::routing::RoutingConfig = serde_json::from_value(serde_json::json!({
            "default_action": "proxy:PROXY",
            "rules": [
                { "kind": "domain_exact", "value": "example.com", "action": "proxy:edge" },
                { "kind": "domain_suffix", "value": "local.test", "action": "direct" },
                { "kind": "port", "value": "25", "action": "block" }
            ]
        }))
        .unwrap();
        cfg.validate_with_routing(Some(&ok)).unwrap();

        let mut unknown_default = ok.clone();
        unknown_default.default_action = "proxy:missing".into();
        assert!(cfg.validate_with_routing(Some(&unknown_default)).is_err());

        let mut unknown_rule = ok.clone();
        unknown_rule.rules[0].action = "proxy:missing".into();
        assert!(cfg.validate_with_routing(Some(&unknown_rule)).is_err());

        for builtin in ["proxy:DIRECT", "proxy:REJECT", "DIRECT", "REJECT"] {
            let mut bad_builtin = ok.clone();
            bad_builtin.rules[0].action = builtin.into();
            assert!(
                cfg.validate_with_routing(Some(&bad_builtin)).is_err(),
                "{builtin}"
            );
        }
    }
}
