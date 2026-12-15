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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum InterfaceMode {
    #[default]
    Auto,
    System,
    Named(String),
}

impl InterfaceMode {
    pub fn is_auto(&self) -> bool {
        matches!(self, Self::Auto)
    }

    pub fn is_system(&self) -> bool {
        matches!(self, Self::System)
    }

    pub fn as_named(&self) -> Option<&str> {
        match self {
            Self::Named(name) => Some(name.as_str()),
            _ => None,
        }
    }

    pub fn mode_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::System => "system",
            Self::Named(_) => "manual",
        }
    }
}

impl Serialize for InterfaceMode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Auto => serializer.serialize_str("auto"),
            Self::System => serializer.serialize_str("system"),
            Self::Named(name) => serializer.serialize_str(name),
        }
    }
}

impl<'de> Deserialize<'de> for InterfaceMode {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
            return Ok(Self::Auto);
        }
        if trimmed.eq_ignore_ascii_case("system") {
            return Ok(Self::System);
        }
        if trimmed.len() > 256 || trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
            return Err(serde::de::Error::custom(
                "invalid egress interface name",
            ));
        }
        Ok(Self::Named(trimmed.to_owned()))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GatewayMode<T> {
    #[default]
    Auto,
    None,
    Static(T),
}

impl<T> GatewayMode<T> {
    pub fn is_auto(&self) -> bool {
        matches!(self, Self::Auto)
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    pub fn as_static(&self) -> Option<&T> {
        match self {
            Self::Static(ip) => Some(ip),
            _ => None,
        }
    }
}

impl<T: std::fmt::Display> Serialize for GatewayMode<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Auto => serializer.serialize_str("auto"),
            Self::None => serializer.serialize_str("none"),
            Self::Static(ip) => serializer.serialize_str(&ip.to_string()),
        }
    }
}

impl<'de, T: std::str::FromStr> Deserialize<'de> for GatewayMode<T> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
            return Ok(Self::Auto);
        }
        if trimmed.eq_ignore_ascii_case("none") {
            return Ok(Self::None);
        }
        trimmed
            .parse::<T>()
            .map(Self::Static)
            .map_err(|_| serde::de::Error::custom("expected 'auto', 'none', or a valid IP address"))
    }
}

/// Global outbound interface and gateway selection across all proxy modes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EgressConfig {
    #[serde(default, skip_serializing_if = "InterfaceMode::is_auto")]
    pub interface: InterfaceMode,
    #[serde(default, skip_serializing_if = "GatewayMode::is_auto")]
    pub gateway: GatewayMode<Ipv4Addr>,
    #[serde(default, skip_serializing_if = "GatewayMode::is_auto")]
    pub gateway6: GatewayMode<Ipv6Addr>,
    #[serde(skip)]
    pub resolved_interface: Option<String>,
    #[serde(skip)]
    pub resolved_friendly_name: Option<String>,
    #[serde(skip)]
    pub resolved_gateway: Option<Ipv4Addr>,
    #[serde(skip)]
    pub resolved_gateway6: Option<Ipv6Addr>,
}

impl EgressConfig {
    pub fn is_default(&self) -> bool {
        self.interface == InterfaceMode::Auto
            && self.gateway == GatewayMode::Auto
            && self.gateway6 == GatewayMode::Auto
    }

    pub fn detects_interface(&self, tun_enabled: bool) -> bool {
        matches!(self.interface, InterfaceMode::Auto)
            || (tun_enabled && matches!(self.interface, InterfaceMode::System))
    }

    pub fn needs_discovery(&self, tun_enabled: bool) -> bool {
        self.detects_interface(tun_enabled)
            || matches!(self.gateway, GatewayMode::Auto)
            || matches!(self.gateway6, GatewayMode::Auto)
    }

    pub fn effective_interface(&self, tun_enabled: bool) -> Option<&str> {
        if !tun_enabled && matches!(self.interface, InterfaceMode::System) {
            return None;
        }
        self.resolved_interface
            .as_deref()
            .or_else(|| self.interface.as_named())
    }

    pub fn effective_gateway4(&self) -> Option<Ipv4Addr> {
        match self.gateway {
            GatewayMode::Static(ip) => Some(ip),
            GatewayMode::None => None,
            GatewayMode::Auto => self.resolved_gateway,
        }
    }

    pub fn effective_gateway6(&self) -> Option<Ipv6Addr> {
        match self.gateway6 {
            GatewayMode::Static(ip) => Some(ip),
            GatewayMode::None => None,
            GatewayMode::Auto => self.resolved_gateway6,
        }
    }

    pub fn gateway_for(&self, cidr: &str) -> Option<IpAddr> {
        if cidr.contains(':') {
            self.effective_gateway6().map(IpAddr::V6)
        } else {
            self.effective_gateway4().map(IpAddr::V4)
        }
    }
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
    #[serde(default = "default_sniff")]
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
            sniff: true,
        }
    }
}
fn default_sniff() -> bool {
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
    /// Windows only: netfilter2 bindings from absolute executable paths to their egress.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub process_bindings: BTreeMap<String, ProcessEgress>,
    // Read legacy instance settings for migration, never export them into profiles.
    #[serde(default, skip_serializing)]
    pub auto_start: bool,
    #[serde(default = "default_shutdown_timeout", skip_serializing)]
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
    #[serde(default, skip_serializing)]
    pub watch_config: bool,
    #[serde(default)]
    pub subscriptions: BTreeMap<String, super::subscription::Subscription>,
    pub system_proxy: Option<SystemProxy>,
    pub tun: Option<Tun>,
    #[serde(default, skip_serializing_if = "EgressConfig::is_default")]
    pub egress: EgressConfig,
    pub dns: Option<super::dns::Config>,
    pub tproxy: Option<Transparent>,
    pub redirect: Option<Transparent>,
    #[serde(default = "default_connect_timeout", skip_serializing)]
    pub connect_timeout_secs: u64,
    /// TCP/proxy handshake budget for node diagnostics and exit probes.
    #[serde(default = "default_diagnostic_connect_timeout", skip_serializing)]
    pub diagnostic_connect_timeout_secs: u64,
    #[serde(default = "default_max_connections", skip_serializing)]
    pub max_connections: usize,
    #[serde(default = "default_udp_flows", skip_serializing)]
    pub max_udp_flows: usize,
    #[serde(default = "default_udp_targets", skip_serializing)]
    pub udp_targets_per_association: usize,
    #[serde(default = "default_udp_idle", skip_serializing)]
    pub udp_idle_timeout_secs: u64,
    #[serde(default = "default_cache_ttl", skip_serializing)]
    pub decision_cache_ttl_secs: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub node_files: Vec<String>,
    #[serde(default)]
    pub outbounds: Vec<OutboundConfig>,
    #[serde(default)]
    pub proxy_groups: BTreeMap<String, crate::groups::Group>,
    #[serde(default, skip_serializing)]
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
    pub fn subscription_sources(&self) -> BTreeMap<String, super::subscription::Subscription> {
        self.subscriptions.clone()
    }

    pub fn needs_routing(&self) -> bool {
        !self.self_routed_inbounds()
    }

    pub fn validate_inbound_presence(&self) -> Result<()> {
        anyhow::ensure!(
            self.http_listen.is_some()
                || self.mixed_listen.is_some()
                || self.socks5_listen.is_some()
                || self.tun.is_some()
                || self.tproxy.is_some()
                || self.redirect.is_some()
                || !self.process_bindings.is_empty()
                || self
                    .dns
                    .as_ref()
                    .is_some_and(|dns| dns.enable && !dns.listen.is_empty()),
            "at least one inbound listener must be configured"
        );
        Ok(())
    }
}

/// Outbound paired with the source label/path that defined it, for cross-source diagnostics.
#[derive(Debug, Clone, Copy)]
pub struct SourcedOutbound<'a> {
    pub outbound: &'a OutboundConfig,
    pub source_label: &'a str,
}

fn validate_outbound_entry(ob: &OutboundConfig) -> Result<()> {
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
                if user.is_empty() || user.len() > 255 || pass.is_empty() || pass.len() > 255 {
                    bail!("invalid credential length for outbound {}", ob.tag());
                }
            }
        }
        _ => {}
    }
    if ob.tag().is_empty() {
        bail!("empty or duplicate outbound tag: {}", ob.tag());
    }
    Ok(())
}

pub(crate) fn validate_outbounds_local(outbounds: &[OutboundConfig]) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for ob in outbounds {
        validate_outbound_entry(ob)?;
        if !seen.insert(ob.tag()) {
            bail!("empty or duplicate outbound tag: {}", ob.tag());
        }
    }
    Ok(())
}

fn validate_node_files(node_files: &[String]) -> Result<()> {
    anyhow::ensure!(
        node_files.len() <= super::MAX_NODE_FILES,
        "at most {} node_files are allowed",
        super::MAX_NODE_FILES
    );
    let mut seen = std::collections::HashSet::new();
    for entry in node_files {
        anyhow::ensure!(
            !entry.trim().is_empty() && !entry.chars().any(char::is_control),
            "invalid node_files entry: {entry:?}"
        );
        let is_toml = entry.ends_with(".toml")
            && std::path::Path::new(entry)
                .extension()
                .and_then(|ext| ext.to_str())
                == Some("toml");
        anyhow::ensure!(is_toml, "node_files entry must end with .toml: {entry:?}");
        anyhow::ensure!(
            seen.insert(entry.as_str()),
            "duplicate node_files entry: {entry:?}"
        );
    }
    Ok(())
}

fn validate_process_bindings_local(
    process_bindings: &BTreeMap<String, ProcessEgress>,
) -> Result<()> {
    anyhow::ensure!(process_bindings.len() <= 256, "too many process bindings");
    let mut paths = std::collections::HashSet::new();
    for (path, egress) in process_bindings {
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
                !tag.trim().is_empty() && !tag.chars().any(char::is_control),
                "invalid process binding outbound: {tag:?}"
            ),
            ProcessEgress::Interface { name } => anyhow::ensure!(
                !name.trim().is_empty() && !name.chars().any(char::is_control),
                "invalid process binding interface"
            ),
            _ => {}
        }
    }
    Ok(())
}

impl ProxyConfig {
    /// Phase 1 pure local validation: checks core fields, `node_files` syntax/bounds,
    /// inline outbound invariants, and group syntax without requiring external node files.
    pub fn validate_local(&self) -> Result<()> {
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
        self.validate_inbound_presence()?;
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
        validate_node_files(&self.node_files)?;
        anyhow::ensure!(
            self.outbounds.len() <= super::MAX_MERGED_OUTBOUNDS,
            "at most {} inline outbounds are allowed",
            super::MAX_MERGED_OUTBOUNDS
        );
        validate_outbounds_local(&self.outbounds)?;
        let inline_tags: std::collections::HashSet<String> = self
            .outbounds
            .iter()
            .map(|ob| ob.tag().to_owned())
            .collect();
        crate::groups::validate_local(&self.proxy_groups, &inline_tags)
            .map_err(anyhow::Error::msg)?;
        validate_process_bindings_local(&self.process_bindings)?;
        Ok(())
    }

    /// Phase 2 validation across merged outbounds from all sources without routing.
    pub fn validate_resolved(
        &self,
        resolved_outbounds: &[SourcedOutbound<'_>],
    ) -> Result<std::collections::HashMap<String, super::protocol::OutboundConfig>> {
        use std::collections::{HashMap, HashSet};
        self.validate_local()?;
        anyhow::ensure!(
            resolved_outbounds.len() <= super::MAX_MERGED_OUTBOUNDS,
            "merged outbound count {} exceeds limit {}",
            resolved_outbounds.len(),
            super::MAX_MERGED_OUTBOUNDS
        );
        let mut map = HashMap::with_capacity(resolved_outbounds.len());
        let mut sources: HashMap<&str, &str> = HashMap::with_capacity(resolved_outbounds.len());
        for entry in resolved_outbounds {
            validate_outbound_entry(entry.outbound)?;
            let tag = entry.outbound.tag();
            if let Some(previous_source) = sources.insert(tag, entry.source_label) {
                bail!(
                    "duplicate outbound tag `{tag}` defined in both `{previous_source}` and `{}`",
                    entry.source_label
                );
            }
            if crate::groups::reserved(tag) {
                bail!(
                    "{tag} is reserved for a built-in proxy group; rename the outbound node in `{}`",
                    entry.source_label
                );
            }
            map.insert(tag.to_owned(), entry.outbound.clone());
        }
        let node_tags: HashSet<String> = map.keys().cloned().collect();
        crate::groups::validate(&self.proxy_groups, &node_tags).map_err(anyhow::Error::msg)?;
        crate::chain::validate(&self.proxy_groups, &map)?;
        for egress in self.process_bindings.values() {
            if let ProcessEgress::Proxy { tag } = egress {
                anyhow::ensure!(
                    map.contains_key(tag) || self.proxy_groups.contains_key(tag),
                    "unknown process binding outbound: {tag}"
                );
            }
        }
        Ok(map)
    }

    /// Phase 2 validation across merged outbounds paired with external routing when needed.
    pub fn validate_resolved_with_routing(
        &self,
        resolved_outbounds: &[SourcedOutbound<'_>],
        routing: Option<&super::routing::RoutingConfig>,
    ) -> Result<std::collections::HashMap<String, super::protocol::OutboundConfig>> {
        let map = self.validate_resolved(resolved_outbounds)?;
        if self.needs_routing() {
            let routing =
                routing.context("routing configuration (<name>.routing.toml) is required")?;
            routing.validate_structure()?;
            let outbounds: Vec<OutboundConfig> = resolved_outbounds
                .iter()
                .map(|entry| entry.outbound.clone())
                .collect();
            routing.validate_actions(&outbounds, &self.proxy_groups)?;
        }
        Ok(map)
    }

    /// Pure structure/reference validation for self-contained inline configs without routing.
    /// Does not read files, bind sockets or inspect the host.
    pub fn validate_structure(
        &self,
    ) -> Result<std::collections::HashMap<String, super::protocol::OutboundConfig>> {
        let sourced: Vec<SourcedOutbound<'_>> = self
            .outbounds
            .iter()
            .map(|outbound| SourcedOutbound {
                outbound,
                source_label: "outbounds",
            })
            .collect();
        self.validate_resolved(&sourced)
    }

    /// Validate self-contained inline proxy structure paired with an external routing configuration when needed.
    pub fn validate_with_routing(
        &self,
        routing: Option<&super::routing::RoutingConfig>,
    ) -> Result<std::collections::HashMap<String, super::protocol::OutboundConfig>> {
        let sourced: Vec<SourcedOutbound<'_>> = self
            .outbounds
            .iter()
            .map(|outbound| SourcedOutbound {
                outbound,
                source_label: "outbounds",
            })
            .collect();
        self.validate_resolved_with_routing(&sourced, routing)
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
            if let InterfaceMode::Named(iface) = &self.egress.interface {
                ensure!(
                    tun.name.as_deref() != Some(iface.as_str()),
                    "TUN cannot be its own egress"
                );
            }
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

    #[test]
    fn egress_serializes_and_parses_intuitively() {
        for (source, mode, gw4, gw6) in [
            ("", InterfaceMode::Auto, GatewayMode::Auto, GatewayMode::Auto),
            (
                "interface='  '\ngateway='auto'\ngateway6=''",
                InterfaceMode::Auto,
                GatewayMode::Auto,
                GatewayMode::Auto,
            ),
            (
                "interface='system'\ngateway='none'",
                InterfaceMode::System,
                GatewayMode::None,
                GatewayMode::Auto,
            ),
            (
                "interface='Wi-Fi'\ngateway='192.168.1.1'\ngateway6='fe80::1'",
                InterfaceMode::Named("Wi-Fi".into()),
                GatewayMode::Static(Ipv4Addr::new(192, 168, 1, 1)),
                GatewayMode::Static("fe80::1".parse().unwrap()),
            ),
        ] {
            let mut egress: EgressConfig = toml::from_str(source).unwrap();
            assert_eq!(egress.interface, mode);
            assert_eq!(egress.gateway, gw4);
            assert_eq!(egress.gateway6, gw6);
            egress.resolved_interface = Some("en0".into());
            let value = toml::Value::try_from(&egress).unwrap();
            assert!(value.get("resolved_interface").is_none());
            let restored: EgressConfig = value.try_into().unwrap();
            assert_eq!(restored.interface, mode);
            assert_eq!(restored.gateway, gw4);
            assert_eq!(restored.gateway6, gw6);
        }
        assert!(toml::from_str::<Tun>("auto_interface=true").is_err());
        assert!(toml::from_str::<Tun>("auto_gateway=true").is_err());
        assert!(toml::from_str::<Tun>("interface='en0'").is_err());
        assert!(toml::from_str::<Tun>("gateway='192.168.1.1'").is_err());
        assert!(toml::from_str::<EgressConfig>("resolved_interface='internal'").is_err());
    }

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
    fn missing_routing_is_rejected_unless_self_routed() {
        let base = minimal_proxy_json();
        let cfg: ProxyConfig = serde_json::from_value(base).unwrap();
        cfg.validate_structure().unwrap();
        let err = cfg.validate_with_routing(None).unwrap_err().to_string();
        assert!(
            err.contains("routing configuration (<name>.routing.toml) is required"),
            "{err}"
        );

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

    #[test]
    fn node_files_local_validation_enforces_bounds_syntax_and_uniqueness() {
        let mut cfg: ProxyConfig = toml::from_str("socks5_listen = '127.0.0.1:1080'\n").unwrap();
        cfg.node_files = vec!["nodes/a.toml".into(), "shared.toml".into()];
        cfg.validate_local().unwrap();

        let serialized = toml::to_string(&ProxyConfig::from(
            toml::from_str::<ProxyConfig>("socks5_listen = '127.0.0.1:1080'\n").unwrap(),
        ))
        .unwrap();
        assert!(!serialized.contains("node_files"));

        for bad in ["", "   ", "nodes.yaml", ".toml", "dir/.toml", "bad\0.toml", "bad\n.toml"] {
            let mut bad_cfg = cfg.clone();
            bad_cfg.node_files = vec![bad.into()];
            assert!(bad_cfg.validate_local().is_err(), "expected {bad:?} to fail");
        }

        let mut dup = cfg.clone();
        dup.node_files = vec!["nodes/a.toml".into(), "nodes/a.toml".into()];
        assert!(dup.validate_local().unwrap_err().to_string().contains("duplicate"));

        let mut too_many = cfg.clone();
        too_many.node_files = (0..=super::super::MAX_NODE_FILES)
            .map(|i| format!("nodes/{i}.toml"))
            .collect();
        assert!(too_many.validate_local().is_err());
    }

    #[test]
    fn two_phase_validation_handles_external_nodes_conflicts_chains_and_limits() {
        let core_toml = r#"
            socks5_listen = "127.0.0.1:1080"
            node_files = ["extra.toml"]

            [proxy_groups.PROXY]
            mode = "select"
            members = ["ext-edge", "relay-exit"]
            selected = "relay-exit"

            [process_bindings."C:\\Windows\\System32\\curl.exe"]
            kind = "proxy"
            tag = "ext-edge"
        "#;
        let core: ProxyConfig = toml::from_str(core_toml).unwrap();
        // Phase 1 passes even though `ext-edge` and `relay-exit` live in external files.
        core.validate_local().unwrap();

        let ext_entry: OutboundConfig = toml::from_str(
            r#"
            tag = "ext-entry"
            kind = "socks5"
            server = "127.0.0.1:7890"
            "#,
        )
        .unwrap();
        let ext_edge: OutboundConfig = toml::from_str(
            r#"
            tag = "ext-edge"
            kind = "socks5"
            server = "127.0.0.1:7891"
            "#,
        )
        .unwrap();
        let relay_exit: OutboundConfig = toml::from_str(
            r#"
            tag = "relay-exit"
            kind = "http"
            server = "127.0.0.1:7892"
            dialer_proxy = "ext-entry"
            "#,
        )
        .unwrap();
        let routing: super::super::routing::RoutingConfig = toml::from_str(
            r#"
            default_action = "proxy:PROXY"
            [[rules]]
            kind = "domain_exact"
            value = "example.com"
            action = "proxy:ext-edge"
            "#,
        )
        .unwrap();

        let resolved = [
            SourcedOutbound {
                outbound: &ext_entry,
                source_label: "extra.toml",
            },
            SourcedOutbound {
                outbound: &ext_edge,
                source_label: "extra.toml",
            },
            SourcedOutbound {
                outbound: &relay_exit,
                source_label: "core.nodes.toml",
            },
        ];
        let map = core
            .validate_resolved_with_routing(&resolved, Some(&routing))
            .unwrap();
        assert_eq!(map.len(), 3);

        // Duplicate across two sources reports BOTH source labels.
        let dup_resolved = [
            SourcedOutbound {
                outbound: &ext_edge,
                source_label: "extra.toml",
            },
            SourcedOutbound {
                outbound: &ext_edge,
                source_label: "core.nodes.toml",
            },
        ];
        let err = core
            .validate_resolved_with_routing(&dup_resolved, Some(&routing))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("extra.toml") && err.contains("core.nodes.toml") && err.contains("ext-edge"),
            "{err}"
        );

        // Reserved tag collision (DIRECT/REJECT/PROXY).
        for reserved in ["DIRECT", "REJECT", "PROXY"] {
            let bad_ob: OutboundConfig = serde_json::from_value(serde_json::json!({
                "tag": reserved,
                "kind": "socks5",
                "server": "127.0.0.1:7890"
            }))
            .unwrap();
            let bad_resolved = [SourcedOutbound {
                outbound: &bad_ob,
                source_label: "core.nodes.toml",
            }];
            let err = core
                .validate_resolved_with_routing(&bad_resolved, Some(&routing))
                .unwrap_err()
                .to_string();
            assert!(err.contains(reserved), "{err}");
        }

        // QUIC node with dialer_proxy is rejected across sources.
        let quic_second: OutboundConfig = toml::from_str(
            r#"
            tag = "relay-exit"
            kind = "native"
            dialer_proxy = "ext-entry"
            [config]
            protocol = "tuic"
            server = "example.com"
            port = 443
            "#,
        )
        .unwrap();
        let bad_chain = [
            SourcedOutbound {
                outbound: &ext_entry,
                source_label: "extra.toml",
            },
            SourcedOutbound {
                outbound: &ext_edge,
                source_label: "extra.toml",
            },
            SourcedOutbound {
                outbound: &quic_second,
                source_label: "core.nodes.toml",
            },
        ];
        assert!(core
            .validate_resolved_with_routing(&bad_chain, Some(&routing))
            .unwrap_err()
            .to_string()
            .contains("QUIC"));

        // MAX_MERGED_OUTBOUNDS limit.
        let many: Vec<OutboundConfig> = (0..=super::super::MAX_MERGED_OUTBOUNDS)
            .map(|i| OutboundConfig::Socks5 {
                tag: format!("n-{i}"),
                dialer_proxy: None,
                server: "127.0.0.1:1080".into(),
                username: None,
                password: None,
            })
            .collect();
        let many_sourced: Vec<SourcedOutbound<'_>> = many
            .iter()
            .map(|outbound| SourcedOutbound {
                outbound,
                source_label: "bulk.nodes.toml",
            })
            .collect();
        assert!(core
            .validate_resolved(&many_sourced)
            .unwrap_err()
            .to_string()
            .contains("exceeds limit"));
    }
}
