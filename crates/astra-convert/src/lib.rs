//! Offline mihomo YAML -> Astra TOML conversion, independent of the proxy core.
mod dns;
mod manager_migration;
pub use manager_migration::normalize_manager_fields;
pub mod share;
pub mod subscription;
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use serde_yaml::Value as Y;
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
};
use toml::{Table, Value as T};

#[derive(Default)]
pub struct Options {
    pub selections: BTreeMap<String, String>,
    pub base_dir: PathBuf,
    pub geoip_database: Option<String>,
    pub geosite_database: Option<String>,
    pub strict_rules: bool,
    /// Input came from a remote subscription: local `file` providers are
    /// refused so a subscription cannot read files from this machine.
    pub remote: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    pub core: String,
    pub routing: String,
    pub warnings: Vec<String>,
    pub nodes: usize,
    pub rule_count: usize,
}

/// Structured 3-document bundle produced by full Mihomo conversion (`--include-config`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertedBundle {
    pub core_toml: String,
    pub nodes_toml: String,
    pub routing_toml: String,
    pub warnings: Vec<String>,
}

/// Clean `NodesConfig` TOML produced by nodes-only conversion without synthetic listeners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertedNodes {
    pub nodes_toml: String,
    pub warnings: Vec<String>,
    pub nodes: usize,
}

/// Result of splitting inline `[[outbounds]]` out of an existing `core.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitNodesResult {
    pub core_toml: String,
    pub nodes_toml: String,
    pub extracted: usize,
}

#[derive(Serialize)]
struct Rule {
    kind: String,
    value: String,
    action: String,
}
#[derive(Serialize)]
struct Routing {
    default_action: String,
    direct_local: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    geoip_database: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    geoip_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    geosite_database: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    geosite_url: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    rule_sets: BTreeMap<String, astra_model::config::ruleset::RuleSet>,
    rules: Vec<Rule>,
}

fn get<'a>(v: &'a Y, key: &str) -> &'a Y {
    v.get(key).unwrap_or(&Y::Null)
}
fn scalar(v: &Y) -> Option<String> {
    match v {
        Y::String(s) => Some(s.clone()),
        Y::Number(n) => Some(n.to_string()),
        _ => None,
    }
}
fn s(v: &Y, key: &str) -> Option<String> {
    scalar(get(v, key))
}
fn required(v: &Y, key: &str) -> Result<String> {
    s(v, key)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("缺少 {key}"))
}
fn seq<'a>(v: &'a Y, key: &str) -> &'a [Y] {
    get(v, key).as_sequence().map(Vec::as_slice).unwrap_or(&[])
}
fn yes(v: &Y, key: &str) -> bool {
    get(v, key).as_bool() == Some(true)
}
fn put(t: &mut Table, key: &str, value: impl Into<String>) {
    t.insert(key.into(), T::String(value.into()));
}
fn copy(t: &mut Table, v: &Y, from: &str, to: &str) {
    if let Some(value) = s(v, from) {
        put(t, to, value);
    }
}
fn port(v: &Y, key: &str) -> Result<Option<u16>> {
    let Some(n) = s(v, key) else {
        return Ok(None);
    };
    let n: u16 = n
        .parse()
        .with_context(|| format!("{key} 必须为 0..65535"))?;
    Ok((n != 0).then_some(n))
}
fn address(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub(crate) fn node(v: &Y, warnings: &mut Vec<String>) -> Result<Table> {
    let tag = required(v, "name")?;
    // Rule Core's action frame permits at most 64 bytes of tag data.
    ensure!(tag.len() <= 64, "节点名称超过 64 字节");
    let kind = required(v, "type")?;
    let server = required(v, "server")?;
    let port = port(v, "port")?.context("缺少非零 port")?;
    let mut out = Table::new();
    put(&mut out, "tag", &tag);
    copy(&mut out, v, "dialer-proxy", "dialer_proxy");
    if matches!(kind.as_str(), "socks5" | "http") {
        ensure!(!yes(v, "tls"), "上游 SOCKS/HTTP TLS 不支持");
        put(&mut out, "kind", kind);
        put(&mut out, "server", address(&server, port));
        let user = s(v, "username");
        let pass = s(v, "password");
        ensure!(
            user.is_some() == pass.is_some(),
            "username/password 必须同时存在"
        );
        if let (Some(user), Some(pass)) = (user, pass) {
            ensure!(
                !user.is_empty() && user.len() <= 255 && !pass.is_empty() && pass.len() <= 255,
                "无效认证长度"
            );
            put(&mut out, "username", user);
            put(&mut out, "password", pass);
        }
        return Ok(out);
    }
    let protocol = match kind.as_str() {
        "ss" => "shadowsocks",
        "vless" | "vmess" | "trojan" | "tuic" | "hysteria2" => &kind,
        _ => bail!("不支持的协议 {kind}"),
    };
    let mut cfg = Table::new();
    put(&mut out, "kind", "native");
    put(&mut cfg, "protocol", protocol);
    put(&mut cfg, "server", &server);
    cfg.insert("port".into(), T::Integer(port.into()));
    if matches!(protocol, "vless" | "vmess" | "tuic") {
        let uuid = required(v, "uuid")?;
        uuid::Uuid::parse_str(&uuid).context("无效 uuid")?;
        put(&mut cfg, "uuid", uuid);
    }
    if matches!(protocol, "trojan" | "shadowsocks" | "tuic" | "hysteria2") {
        put(&mut cfg, "password", required(v, "password")?);
    }
    if protocol == "shadowsocks" {
        ensure!(
            get(v, "plugin").is_null() || s(v, "plugin").as_deref() == Some(""),
            "SS plugin 不支持"
        );
        put(&mut cfg, "cipher", required(v, "cipher")?);
    }
    if protocol == "vmess" {
        ensure!(
            s(v, "alterId").is_none_or(|s| s == "0"),
            "旧版 VMess alterId 不支持"
        );
        let cipher = s(v, "cipher").unwrap_or_else(|| "auto".into());
        ensure!(
            matches!(
                cipher.as_str(),
                "auto" | "aes-128-gcm" | "chacha20-poly1305"
            ),
            "不支持的 VMess cipher"
        );
        put(&mut cfg, "cipher", cipher);
    }
    if protocol == "vless" {
        copy(&mut cfg, v, "flow", "flow");
        copy(&mut cfg, v, "encryption", "encryption");
    }
    if protocol == "tuic" {
        if let Some(mode) = s(v, "udp-relay-mode") {
            ensure!(
                matches!(mode.as_str(), "native" | "quic"),
                "无效 TUIC UDP 模式"
            );
            put(&mut cfg, "tuic_udp_mode", mode);
        }
        if let Some(cc) = s(v, "congestion-controller") {
            ensure!(
                matches!(cc.as_str(), "cubic" | "bbr" | "new_reno"),
                "无效拥塞控制算法"
            );
            put(&mut cfg, "congestion_control", cc);
        }
    }
    if protocol == "hysteria2" {
        if let Some(obfs) = s(v, "obfs").filter(|x| !x.is_empty()) {
            ensure!(obfs == "salamander", "不支持的 Hysteria2 obfs");
            put(&mut cfg, "obfs_password", required(v, "obfs-password")?);
        }
        copy(&mut cfg, v, "fingerprint", "pin_sha256");
    }
    let reality = get(v, "reality-opts");
    let tls =
        yes(v, "tls") || !reality.is_null() || matches!(protocol, "trojan" | "tuic" | "hysteria2");
    if tls {
        let mut t = Table::new();
        put(
            &mut t,
            "server_name",
            s(v, "servername")
                .or_else(|| s(v, "sni"))
                .filter(|x| !x.is_empty())
                .unwrap_or(server),
        );
        if !matches!(protocol, "tuic" | "hysteria2") {
            copy(&mut t, v, "client-fingerprint", "fingerprint");
            copy(&mut t, v, "fingerprint", "cert_pin_sha256");
            if !reality.is_null() {
                put(
                    &mut t,
                    "reality_public_key",
                    required(reality, "public-key")?,
                );
                copy(&mut t, reality, "short-id", "reality_short_id");
            }
        }
        if yes(v, "skip-cert-verify") {
            warnings.push(format!(
                "节点 {tag}: 忽略 skip-cert-verify，Astra 仍验证证书"
            ));
        }
        cfg.insert("tls".into(), T::Table(t));
    }
    let network = s(v, "network").unwrap_or_else(|| "tcp".into());
    ensure!(
        !matches!(protocol, "shadowsocks" | "tuic" | "hysteria2") || network == "tcp",
        "该协议不支持额外传输"
    );
    let (transport, opts) = match network.as_str() {
        "tcp" => ("tcp", ""),
        "ws" if yes(get(v, "ws-opts"), "v2ray-http-upgrade") => ("http_upgrade", "ws-opts"),
        "ws" => ("ws", "ws-opts"),
        "grpc" => ("grpc", "grpc-opts"),
        "http-upgrade" | "httpupgrade" => ("http_upgrade", "http-upgrade-opts"),
        "xhttp" => ("xhttp", "xhttp-opts"),
        _ => bail!("不支持的传输 {network}"),
    };
    if transport != "tcp" {
        let opt = get(v, opts);
        let mut t = Table::new();
        put(&mut t, "kind", transport);
        copy(&mut t, opt, "path", "path");
        copy(&mut t, opt, "host", "host");
        copy(&mut t, opt, "grpc-service-name", "service_name");
        if transport == "xhttp" {
            put(
                &mut t,
                "mode",
                s(opt, "mode").unwrap_or_else(|| "auto".into()),
            );
        }
        if let Some(headers) = get(opt, "headers").as_mapping() {
            let mut h = Table::new();
            for (key, value) in headers {
                if let (Some(key), Some(value)) = (key.as_str(), scalar(value)) {
                    if key.eq_ignore_ascii_case("host") {
                        put(&mut t, "host", &value);
                    } else {
                        put(&mut h, key, value);
                    }
                }
            }
            if transport != "grpc" {
                t.insert("headers".into(), T::Table(h));
            }
        }
        cfg.insert("transport".into(), T::Table(t));
    }
    if let Some(smux) = get(v, "smux").as_mapping() {
        let smux = Y::Mapping(smux.clone());
        if yes(&smux, "enabled") && matches!(protocol, "vless" | "vmess") {
            put(
                &mut cfg,
                "mux",
                s(&smux, "protocol").unwrap_or_else(|| "smux".into()),
            );
        }
    }
    out.insert("config".into(), T::Table(cfg));
    Ok(out)
}

struct Resolver<'a> {
    nodes: &'a HashSet<String>,
    aliases: BTreeMap<String, String>,
    groups: BTreeMap<String, &'a Y>,
    options: &'a Options,
    preserved: HashSet<String>,
}
impl Resolver<'_> {
    fn resolve(&self, name: &str, seen: &mut HashSet<String>) -> Option<String> {
        match name {
            "DIRECT" => return Some("direct".into()),
            "REJECT" | "REJECT-DROP" => return Some("block".into()),
            _ => {}
        }
        if self.nodes.contains(name) {
            return Some(format!("proxy:{name}"));
        }
        if let Some(action) = self.aliases.get(name) {
            return Some(action.clone());
        }
        if self.preserved.contains(name) {
            return Some(format!("proxy:{name}"));
        }
        if seen.len() >= 64 || !seen.insert(name.into()) {
            return None;
        }
        let group = self.groups.get(name)?;
        if !matches!(
            s(group, "type").as_deref(),
            Some("select" | "url-test" | "fallback" | "load-balance" | "relay")
        ) {
            return None;
        }
        if let Some(selected) = self.options.selections.get(name) {
            return self.resolve(selected, seen);
        }
        for member in seq(group, "proxies").iter().filter_map(Y::as_str) {
            if let Some(action) = self.resolve(member, &mut seen.clone()) {
                return Some(action);
            }
        }
        None
    }
    fn action(&self, name: &str) -> Option<String> {
        self.resolve(name, &mut HashSet::new())
    }
}

fn native_groups(
    resolver: &Resolver<'_>,
) -> (
    BTreeMap<String, astra_model::groups::Group>,
    Vec<(String, String)>,
) {
    use astra_model::groups::{Group, Mode};
    let names: HashSet<_> = resolver
        .groups
        .iter()
        .filter(|(_, g)| {
            matches!(
                s(g, "type").as_deref(),
                Some("select" | "url-test" | "fallback" | "load-balance" | "relay")
            )
        })
        .map(|(name, _)| name.clone())
        .collect();
    let mut candidates = BTreeMap::new();
    let mut errors = Vec::new();
    for name in &names {
        let source = resolver.groups[name];
        let parsed = (|| -> Result<Group> {
            let member = |name: &str| -> Result<String> {
                if names.contains(name) || resolver.nodes.contains(name) {
                    return Ok(name.into());
                }
                let action = resolver
                    .action(name)
                    .with_context(|| format!("不可用的代理组成员 {name}"))?;
                Ok(match action.as_str() {
                    "direct" => "DIRECT".into(),
                    "block" => "REJECT".into(),
                    _ => action
                        .strip_prefix("proxy:")
                        .context("无效代理组成员")?
                        .into(),
                })
            };
            let members = seq(source, "proxies")
                .iter()
                .map(|m| member(m.as_str().context("代理组成员必须是名称")?))
                .collect::<Result<Vec<_>>>()?;
            let selected = resolver
                .options
                .selections
                .get(name)
                .cloned()
                .or_else(|| s(source, "default-selected"))
                .as_ref()
                .map(|v| member(v))
                .transpose()?;
            let integer = |key: &str, default| -> Result<u64> {
                if get(source, key).is_null() {
                    Ok(default)
                } else {
                    get(source, key)
                        .as_u64()
                        .with_context(|| format!("{key} 必须是非负整数"))
                }
            };
            Ok(Group {
                mode: if s(source, "type").as_deref() == Some("relay") {
                    Mode::Relay
                } else if selected.is_some() || s(source, "type").as_deref() == Some("select") {
                    Mode::Select
                } else {
                    match s(source, "type").as_deref() {
                        Some("fallback") => Mode::Fallback,
                        Some("load-balance") => Mode::LoadBalance,
                        _ => Mode::Auto,
                    }
                },
                members,
                include_all: yes(source, "include-all-proxies") || yes(source, "include-all"),
                filter: s(source, "filter"),
                exclude_filter: s(source, "exclude-filter"),
                selected,
                url: s(source, "url").unwrap_or_else(|| Group::default().url),
                interval: integer("interval", 300)?,
                timeout_ms: integer("timeout", 5000)?,
                tolerance_ms: integer("tolerance", 50)?,
                ..Default::default()
            })
        })();
        match parsed {
            Ok(group) => {
                candidates.insert(name.clone(), group);
            }
            Err(e) => errors.push((name.clone(), format!("{e:#}"))),
        }
    }
    let mut valid = BTreeMap::new();
    for name in candidates.keys() {
        let mut subset = BTreeMap::new();
        let mut pending = vec![name.clone()];
        while let Some(name) = pending.pop() {
            if subset.contains_key(&name) {
                continue;
            }
            if let Some(group) = candidates.get(&name) {
                pending.extend(
                    group
                        .members
                        .iter()
                        .filter(|m| candidates.contains_key(*m))
                        .cloned(),
                );
                subset.insert(name, group.clone());
            }
        }
        match astra_model::groups::validate(&subset, resolver.nodes) {
            Ok(_) => {
                valid.insert(name.clone(), candidates[name].clone());
            }
            Err(e) => errors.push((name.clone(), e)),
        }
    }
    (valid, errors)
}

pub(crate) struct ConvertedParts {
    pub(crate) core: Table,
    pub(crate) outbounds: Vec<T>,
    pub(crate) routing: Routing,
    pub(crate) warnings: Vec<String>,
    pub(crate) node_count: usize,
    pub(crate) rule_count: usize,
}

pub(crate) fn format_proxy_groups_table(
    proxy_groups: BTreeMap<String, astra_model::groups::Group>,
) -> Result<Table> {
    let defaults = Table::try_from(astra_model::groups::Group::default())?;
    let mut tables = Table::new();
    for (name, group) in proxy_groups {
        let mut fields = Table::try_from(group)?;
        // Keep the group definition readable, including an intentionally empty member list.
        fields.retain(|key, value| {
            matches!(key, "mode" | "members") || defaults.get(key) != Some(value)
        });
        tables.insert(name, T::Table(fields));
    }
    Ok(tables)
}

pub(crate) fn serialize_nodes_table(outbounds: Vec<T>) -> Result<String> {
    serialize_nodes_document(None, BTreeMap::new(), outbounds)
}

pub(crate) fn serialize_nodes_document(
    subscription: Option<astra_model::config::subscription::Subscription>,
    proxy_groups: BTreeMap<String, astra_model::groups::Group>,
    outbounds: Vec<T>,
) -> Result<String> {
    if subscription.is_none() && proxy_groups.is_empty() && outbounds.is_empty() {
        return Ok(String::new());
    }
    let mut table = Table::new();
    if let Some(sub) = subscription {
        table.insert("subscription".into(), T::try_from(sub)?);
    }
    if !proxy_groups.is_empty() {
        table.insert(
            "proxy_groups".into(),
            T::Table(format_proxy_groups_table(proxy_groups)?),
        );
    }
    if !outbounds.is_empty() {
        table.insert("outbounds".into(), T::Array(outbounds));
    }
    let nodes_toml = toml::to_string_pretty(&table)?;
    astra_model::config::nodes::validate_nodes_text(&nodes_toml).map_err(anyhow::Error::msg)?;
    Ok(nodes_toml)
}

pub(crate) fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn is_reserved_node_tag(name: &str) -> bool {
    matches!(name, "PROXY" | "DIRECT" | "REJECT" | "REJECT-DROP")
}

pub(crate) fn disambiguate_node_tag(
    raw: &str,
    used: &HashSet<String>,
) -> (String, Option<String>) {
    if raw.len() <= 64 && !is_reserved_node_tag(raw) && !used.contains(raw) {
        return (raw.to_owned(), None);
    }
    if !is_reserved_node_tag(raw) && raw.len() > 64 {
        let truncated = truncate_utf8(raw, 64);
        if !truncated.is_empty() && !is_reserved_node_tag(truncated) && !used.contains(truncated) {
            return (
                truncated.to_owned(),
                Some(format!("节点 {raw} 名称超过 64 字节，已截断为 {truncated}")),
            );
        }
    }
    let mut index = 2usize;
    loop {
        let suffix = format!("-{index}");
        let stem = truncate_utf8(raw, 64usize.saturating_sub(suffix.len()));
        let candidate = format!("{stem}{suffix}");
        if !is_reserved_node_tag(&candidate) && !used.contains(&candidate) {
            let reason = if is_reserved_node_tag(raw) {
                "与内置策略重名"
            } else if raw.len() > 64 {
                "名称超长或重名"
            } else {
                "名称重复"
            };
            return (
                candidate.clone(),
                Some(format!("节点 {raw} {reason}，已重命名为 {candidate}")),
            );
        }
        index += 1;
    }
}

pub(crate) fn bundle_from_parts(parts: ConvertedParts) -> Result<(ConvertedBundle, usize, usize)> {
    let core_toml = toml::to_string_pretty(&parts.core)?;
    let nodes_toml = serialize_nodes_table(parts.outbounds)?;
    let routing_toml = toml::to_string_pretty(&parts.routing)?;
    let nodes_cfg = astra_model::config::nodes::validate_nodes_text(&nodes_toml)
        .map_err(anyhow::Error::msg)?;
    let parsed: astra_model::config::proxy::ProxyConfig = toml::from_str(&core_toml)?;
    let parsed_routing: astra_model::config::routing::RoutingConfig =
        toml::from_str(&routing_toml)?;
    let sourced: Vec<astra_model::config::SourcedOutbound<'_>> = nodes_cfg
        .outbounds
        .iter()
        .map(|outbound| astra_model::config::SourcedOutbound {
            outbound,
            source_label: "core.nodes.toml",
        })
        .collect();
    parsed.validate_resolved_with_routing(&sourced, Some(&parsed_routing))?;
    Ok((
        ConvertedBundle {
            core_toml,
            nodes_toml,
            routing_toml,
            warnings: parts.warnings,
        },
        parts.node_count,
        parts.rule_count,
    ))
}

/// Convert a full Clash/Mihomo YAML profile into the split 3-document Astra bundle.
pub fn convert_bundle(input: &str, options: &Options) -> Result<ConvertedBundle> {
    let user_agent = subscription::Subscription::default().user_agent;
    subscription::convert_clash_bundle(input, options, &user_agent)
}

/// Convert share links or Clash/Mihomo YAML into clean `NodesConfig` TOML (`[[outbounds]]` only).
pub fn convert_nodes_only(input: &str, options: &Options) -> Result<ConvertedNodes> {
    let user_agent = subscription::Subscription::default().user_agent;
    subscription::convert_nodes_only(input, options, &user_agent)
}

/// Convert share links or Clash/Mihomo YAML (including `proxy-groups` and `proxy-providers`)
/// into `NodesConfig` TOML (`[proxy_groups]` + `[[outbounds]]`).
pub fn convert_node_group_file(input: &str, options: &Options) -> Result<ConvertedNodes> {
    let user_agent = subscription::Subscription::default().user_agent;
    subscription::convert_node_group_file_with_ua(input, options, &user_agent)
}

struct ExtractedProxies {
    nodes: HashSet<String>,
    outbounds: Vec<T>,
    aliases: BTreeMap<String, String>,
}

fn extract_proxies_from_yaml_root(
    root: &Y,
    fail_on_invalid_node: bool,
    warnings: &mut Vec<String>,
) -> Result<ExtractedProxies> {
    let mut nodes = HashSet::new();
    let mut outbounds = Vec::new();
    let mut aliases = BTreeMap::new();
    for (i, v) in seq(root, "proxies").iter().enumerate() {
        let configured_name = s(v, "name").filter(|name| !name.is_empty());
        let raw_name = configured_name
            .clone()
            .unwrap_or_else(|| format!("proxies[{i}]"));
        match s(v, "type").as_deref() {
            Some("direct") => {
                aliases.insert(raw_name, "direct".into());
                continue;
            }
            Some("reject") => {
                aliases.insert(raw_name, "block".into());
                continue;
            }
            _ => {}
        }
        let (final_name, rename_warning) = disambiguate_node_tag(&raw_name, &nodes);
        let rewritten;
        let entry_v = if final_name != raw_name || configured_name.is_none() {
            if let Some(mut map) = v.as_mapping().cloned() {
                map.insert(Y::String("name".into()), Y::String(final_name.clone()));
                rewritten = Y::Mapping(map);
                &rewritten
            } else {
                v
            }
        } else {
            v
        };
        let mut node_warnings = Vec::new();
        match node(entry_v, &mut node_warnings) {
            Ok(outbound) => {
                nodes.insert(final_name);
                if let Some(w) = rename_warning {
                    warnings.push(w);
                }
                warnings.extend(node_warnings);
                outbounds.push(T::Table(outbound));
            }
            Err(err) => {
                warnings.extend(node_warnings);
                if fail_on_invalid_node {
                    return Err(err).with_context(|| format!("节点 {raw_name}"));
                }
                warnings.push(format!("跳过节点 {raw_name}: {err}"));
            }
        }
    }
    Ok(ExtractedProxies {
        nodes,
        outbounds,
        aliases,
    })
}

pub(crate) fn extract_nodes_from_yaml(input: &str, fail_on_invalid_node: bool) -> Result<ConvertedNodes> {
    let mut root: Y = serde_yaml::from_str(input).context("无法解析 mihomo YAML")?;
    root.apply_merge().context("无效 YAML 合并键")?;
    ensure!(root.is_mapping(), "配置根节点必须是映射");
    ensure!(
        get(&root, "proxies").is_null() || get(&root, "proxies").is_sequence(),
        "proxies 必须是数组"
    );
    let mut warnings = vec!["仅转换有对应能力的字段；其他字段忽略，未执行节点连通性检查".into()];
    let extracted = extract_proxies_from_yaml_root(&root, fail_on_invalid_node, &mut warnings)?;
    let node_count = extracted.outbounds.len();
    let nodes_toml = serialize_nodes_table(extracted.outbounds)?;
    Ok(ConvertedNodes {
        nodes_toml,
        warnings,
        nodes: node_count,
    })
}

pub(crate) fn extract_node_group_from_yaml(
    input: &str,
    options: &Options,
) -> Result<ConvertedNodes> {
    let mut root: Y = serde_yaml::from_str(input).context("无法解析 mihomo YAML")?;
    root.apply_merge().context("无效 YAML 合并键")?;
    ensure!(root.is_mapping(), "配置根节点必须是映射");
    for key in ["proxies", "proxy-groups"] {
        ensure!(
            get(&root, key).is_null() || get(&root, key).is_sequence(),
            "{key} 必须是数组"
        );
    }
    let mut warnings = vec!["仅转换有对应能力的字段；其他字段忽略，未执行节点连通性检查".into()];
    let extracted = extract_proxies_from_yaml_root(&root, false, &mut warnings)?;
    let nodes = extracted.nodes;
    let outbounds = extracted.outbounds;
    let aliases = extracted.aliases;

    let mut names = nodes.clone();
    let mut groups = BTreeMap::new();
    for group in seq(&root, "proxy-groups") {
        if let Some(name) = s(group, "name").filter(|n| !n.trim().is_empty()) {
            if matches!(name.as_str(), "DIRECT" | "REJECT" | "REJECT-DROP")
                || name.len() > 64
                || name.chars().any(char::is_control)
            {
                warnings.push(format!("跳过代理组 {name}: 名称无效或与内置策略冲突"));
                continue;
            }
            if !names.insert(name.clone()) {
                warnings.push(format!("跳过代理组 {name}: 与已有节点或代理组重名"));
                continue;
            }
            groups.insert(name, group);
        } else {
            warnings.push("跳过无名称代理组".into());
        }
    }

    let mut resolver = Resolver {
        nodes: &nodes,
        aliases,
        groups,
        options,
        preserved: HashSet::new(),
    };
    let (proxy_groups, group_errors) = native_groups(&resolver);
    for (name, source) in &resolver.groups {
        if s(source, "type").as_deref() == Some("load-balance")
            && s(source, "strategy").as_deref() != Some("round-robin")
        {
            warnings.push(format!("代理组 {name}: load-balance 使用健康节点轮询，未保留 consistent-hashing / sticky-sessions 策略"));
        }
    }
    resolver.preserved.extend(proxy_groups.keys().cloned());
    for (name, error) in group_errors {
        warnings.push(format!("代理组 {name} 无法保留: {error}"));
    }
    for name in resolver.groups.keys() {
        if resolver.preserved.contains(name) {
            continue;
        }
        warnings.push(match resolver.action(name) {
            Some(action) => {
                format!("代理组 {name} 固定为 {action}，不保留测速/故障转移/负载均衡")
            }
            None => format!("跳过代理组 {name}: 无可用成员、循环或类型不支持"),
        });
    }

    let node_count = outbounds.len();
    let nodes_toml = serialize_nodes_document(None, proxy_groups, outbounds)?;
    Ok(ConvertedNodes {
        nodes_toml,
        warnings,
        nodes: node_count,
    })
}

pub fn convert(input: &str, options: &Options) -> Result<Converted> {
    convert_with_subscription(input, options, None)
}

fn convert_with_subscription(
    input: &str,
    options: &Options,
    previous: Option<&subscription::Subscription>,
) -> Result<Converted> {
    let mut parts = convert_parts(input, options, previous)?;
    parts
        .core
        .insert("outbounds".into(), T::Array(parts.outbounds));
    let core_toml = toml::to_string_pretty(&parts.core)?;
    let routing_toml = toml::to_string_pretty(&parts.routing)?;
    let parsed: astra_model::config::proxy::ProxyConfig = toml::from_str(&core_toml)?;
    let parsed_routing: astra_model::config::routing::RoutingConfig =
        toml::from_str(&routing_toml)?;
    parsed.validate_with_routing(Some(&parsed_routing))?;
    Ok(Converted {
        core: core_toml,
        routing: routing_toml,
        nodes: parts.node_count,
        rule_count: parts.rule_count,
        warnings: parts.warnings,
    })
}

pub(crate) fn convert_parts(
    input: &str,
    options: &Options,
    previous: Option<&subscription::Subscription>,
) -> Result<ConvertedParts> {
    let mut root: Y = serde_yaml::from_str(input).context("无法解析 mihomo YAML")?;
    root.apply_merge().context("无效 YAML 合并键")?;
    ensure!(root.is_mapping(), "配置根节点必须是映射");
    for key in ["proxies", "proxy-groups", "rules"] {
        ensure!(
            get(&root, key).is_null() || get(&root, key).is_sequence(),
            "{key} 必须是数组"
        );
    }
    let mut warnings = vec!["仅转换有对应能力的字段；其他字段忽略，未执行节点连通性检查".into()];
    let mut core = Table::new();
    // Preserve explicit LAN access and inbound authentication.
    let host = if !yes(&root, "allow-lan") {
        "127.0.0.1".to_owned()
    } else {
        match s(&root, "bind-address").as_deref() {
            None | Some("*") => "0.0.0.0".into(),
            Some(host) => {
                host.parse::<std::net::IpAddr>()
                    .context("bind-address 必须是 IP 或 *")?;
                host.into()
            }
        }
    };
    for (source, target) in [
        ("lan-allowed-ips", "lan_allowed_ips"),
        ("lan-disallowed-ips", "lan_disallowed_ips"),
        ("skip-auth-prefixes", "skip_auth_prefixes"),
    ] {
        if !get(&root, source).is_null() {
            let prefixes = seq(&root, source)
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(|v| toml::Value::String(v.into()))
                        .context("inbound prefixes must be strings")
                })
                .collect::<Result<Vec<_>>>()?;
            core.insert(target.into(), toml::Value::Array(prefixes));
        }
    }
    for key in [
        "lan_allowed_ips",
        "lan_disallowed_ips",
        "skip_auth_prefixes",
    ] {
        if let Some(prefixes) = core.get(key).and_then(toml::Value::as_array) {
            ensure!(prefixes.len() <= 256, "too many inbound ACL prefixes");
            for prefix in prefixes {
                prefix
                    .as_str()
                    .unwrap()
                    .parse::<ipnet::IpNet>()
                    .context("invalid inbound CIDR prefix")?;
            }
        }
    }
    let mixed = port(&root, "mixed-port")?;
    let socks = port(&root, "socks-port")?;
    let http = port(&root, "port")?;
    if let Some(port) = socks {
        put(&mut core, "socks5_listen", address(&host, port));
    }
    if let Some(port) = http {
        ensure!(Some(port) != socks, "SOCKS5 和 HTTP 不能共用端口");
        put(&mut core, "http_listen", address(&host, port));
    }
    if let Some(port) = mixed {
        ensure!(
            Some(port) != socks && Some(port) != http,
            "mixed-port 必须与 socks-port / port 不同"
        );
        put(&mut core, "mixed_listen", address(&host, port));
    }
    let authentication = seq(&root, "authentication")
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .context("authentication entries must be strings")
        })
        .collect::<Result<Vec<_>>>()?;
    if !authentication.is_empty() {
        core.insert(
            "authentication".into(),
            toml::Value::try_from(authentication)?,
        );
    }
    if socks.is_none() && http.is_none() && mixed.is_none() {
        put(&mut core, "socks5_listen", "127.0.0.1:1080");
        warnings.push("无可转换入站，使用 SOCKS5 127.0.0.1:1080".into());
    }
    if !get(&root, "dns").is_null() {
        core.insert(
            "dns".into(),
            dns::convert(get(&root, "dns"), &mut warnings)?,
        );
    }
    for key in [
        "tun",
        "sniffer",
        "proxy-providers",
        "listeners",
        "redir-port",
        "tproxy-port",
        "hosts",
        "external-controller",
    ] {
        if !get(&root, key).is_null() {
            warnings.push(format!("忽略顶层配置 {key}"));
        }
    }
    let mut nodes = HashSet::new();
    let mut names = HashSet::new();
    let mut outbounds = Vec::new();
    let mut aliases = BTreeMap::new();
    for (i, v) in seq(&root, "proxies").iter().enumerate() {
        let configured_name = s(v, "name").filter(|name| !name.is_empty());
        let name = configured_name
            .clone()
            .unwrap_or_else(|| format!("proxies[{i}]"));
        ensure!(names.insert(name.clone()), "重复名称 {name}");
        ensure!(
            !matches!(name.as_str(), "DIRECT" | "REJECT" | "REJECT-DROP"),
            "名称与内置策略冲突 {name}"
        );
        match s(v, "type").as_deref() {
            Some("direct") => {
                aliases.insert(name, "direct".into());
                continue;
            }
            Some("reject") => {
                aliases.insert(name, "block".into());
                continue;
            }
            _ => {}
        }
        let mut node_warnings = Vec::new();
        let parsed = node(v, &mut node_warnings);
        warnings.extend(node_warnings);
        match parsed {
            Ok(outbound) => {
                nodes.insert(name);
                outbounds.push(T::Table(outbound));
            }
            Err(err) => {
                let detail = format!("跳过节点 {name}: {err}");
                ensure!(
                    !previous.is_some_and(|source| source.managed_nodes.contains(&name)
                        || (configured_name.is_none() && !source.managed_nodes.is_empty())),
                    "{detail}"
                );
                warnings.push(detail);
            }
        }
    }
    let mut groups = BTreeMap::new();
    for group in seq(&root, "proxy-groups") {
        if let Some(name) = s(group, "name") {
            ensure!(names.insert(name.clone()), "重复名称 {name}");
            ensure!(
                !matches!(name.as_str(), "DIRECT" | "REJECT" | "REJECT-DROP"),
                "代理组名称与内置策略冲突"
            );
            groups.insert(name, group);
        } else {
            warnings.push("跳过无名称代理组".into());
        }
    }
    let mut resolver = Resolver {
        nodes: &nodes,
        aliases,
        groups,
        options,
        preserved: HashSet::new(),
    };
    let (mut proxy_groups, group_errors) = native_groups(&resolver);
    for (name, source) in &resolver.groups {
        if s(source, "type").as_deref() == Some("load-balance")
            && s(source, "strategy").as_deref() != Some("round-robin")
        {
            warnings.push(format!("代理组 {name}: load-balance 使用健康节点轮询，未保留 consistent-hashing / sticky-sessions 策略"));
        }
    }
    astra_model::groups::validate(&proxy_groups, &nodes)
        .map_err(anyhow::Error::msg)
        .context("代理组配置超过原生限制或包含无效引用")?;
    resolver.preserved.extend(proxy_groups.keys().cloned());
    for (name, error) in group_errors {
        warnings.push(format!("代理组 {name} 无法保留: {error}"));
    }
    for (group, selected) in &options.selections {
        let spec = resolver
            .groups
            .get(group)
            .with_context(|| format!("--select 代理组不存在: {group}"))?;
        ensure!(
            seq(spec, "proxies")
                .iter()
                .any(|x| x.as_str() == Some(selected)),
            "--select 目标不是代理组成员: {group}"
        );
        ensure!(
            resolver.action(group).is_some(),
            "--select 目标不可转换或存在循环: {group}"
        );
    }
    for name in resolver.groups.keys() {
        if resolver.preserved.contains(name) {
            continue;
        }
        ensure!(
            !previous.is_some_and(|source| source.managed_groups.contains(name)),
            "无法转换已有代理组 {name}"
        );
        warnings.push(match resolver.action(name) {
            Some(action) => {
                format!("代理组 {name} 固定为 {action}，不保留测速/故障转移/负载均衡")
            }
            None => format!("跳过代理组 {name}: 无可用成员、循环或类型不支持"),
        });
    }
    let mut providers = BTreeMap::new();
    if let Some(mapping) = get(&root, "rule-providers").as_mapping() {
        for (index, (name, provider)) in mapping.iter().enumerate() {
            let name = name
                .as_str()
                .context("rule-provider name must be a string")?
                .to_owned();
            let parsed = (|| -> Result<astra_model::config::ruleset::RuleSet> {
                let behavior = required(provider, "behavior")?;
                let format = s(provider, "format").unwrap_or_else(|| "yaml".into());
                let mut source = astra_model::config::ruleset::RuleSet {
                    behavior,
                    format,
                    ..Default::default()
                };
                source.interval = if get(provider, "interval").is_null() {
                    86400
                } else {
                    get(provider, "interval")
                        .as_u64()
                        .context("interval must be a nonnegative integer")?
                };
                match required(provider, "type")?.as_str() {
                    "inline" => {
                        source.payload = seq(provider, "payload")
                            .iter()
                            .map(|item| {
                                item.as_str()
                                    .map(str::to_owned)
                                    .context("provider payload must contain strings")
                            })
                            .collect::<Result<_>>()?;
                        source.validate()?;
                        source.parse_entries(&source.payload)?;
                    }
                    "file" => {
                        source.path = Some(
                            astra_model::config::resolve(
                                &options.base_dir,
                                &required(provider, "path")?,
                            )
                            .to_string_lossy()
                            .into_owned(),
                        );
                    }
                    "http" => {
                        source.url = Some(required(provider, "url")?);
                        source.path =
                            Some(format!("rule-cache/provider-{index}.{}", source.format));
                        for key in ["proxy", "header", "path-in-bundle", "size-limit"] {
                            if !get(provider, key).is_null() {
                                warnings.push(format!(
                                    "规则集 {name}: 未映射 {key}，资源由规则核心直接下载"
                                ));
                            }
                        }
                    }
                    other => bail!("unsupported provider type: {other}"),
                }
                source.validate()?;
                Ok(source)
            })();
            match parsed {
                Ok(source) => {
                    providers.insert(name, source);
                }
                Err(error) => {
                    if options.strict_rules {
                        return Err(error).context(format!("rule-provider {name}"));
                    }
                    warnings.push(format!("规则集 {name} 不可转换: {error}"));
                }
            }
        }
    }
    let mut routing = Routing {
        default_action: "block".into(),
        direct_local: false,
        geoip_database: options.geoip_database.clone(),
        geoip_url: None,
        geosite_database: options.geosite_database.clone(),
        geosite_url: if options.geosite_database.is_some() {
            None
        } else {
            s(get(&root, "geox-url"), "geosite")
        },
        rule_sets: BTreeMap::new(),
        rules: Vec::new(),
    };
    let mode = s(&root, "mode")
        .unwrap_or_else(|| "rule".into())
        .to_ascii_lowercase();
    match mode.as_str() {
        "direct" => routing.default_action = "direct".into(),
        "global" => {
            routing.default_action = resolver.action("GLOBAL").unwrap_or_else(|| "block".into());
            warnings.push(format!(
                "global 模式固定为 {}；可用 --select GLOBAL=成员 指定",
                routing.default_action
            ));
        }
        "rule" => {
            let mut matched = false;
            for (i, spec) in seq(&root, "rules").iter().enumerate() {
                let Some(spec) = spec.as_str() else {
                    ensure!(!options.strict_rules, "规则 {} 必须为字符串", i + 1);
                    warnings.push(format!("跳过规则 {}: 必须为字符串", i + 1));
                    continue;
                };
                let parts: Vec<_> = spec.split(',').map(str::trim).collect();
                let final_rule = parts.first() == Some(&"MATCH");
                let target = if final_rule {
                    parts.get(1)
                } else {
                    parts.get(2)
                };
                let action = target.and_then(|name| resolver.action(name));
                let Some(action) = action else {
                    ensure!(
                        !options.strict_rules,
                        "规则 {} 的策略不存在或不可转换",
                        i + 1
                    );
                    warnings.push(format!("跳过规则 {}: 策略不存在或不可转换", i + 1));
                    continue;
                };
                if final_rule && parts.len() == 2 {
                    routing.default_action = action;
                    matched = true;
                    break;
                }
                let result = parse_rule(&parts).map(|(kind, value)| Rule {
                    kind,
                    value,
                    action,
                });
                match result {
                    Ok(rule) => {
                        if rule.kind == "rule_set" {
                            let source = providers.get(&rule.value).with_context(|| {
                                format!(
                                    "RULE-SET references missing or unsupported provider: {}",
                                    rule.value
                                )
                            })?;
                            routing.rule_sets.insert(rule.value.clone(), source.clone());
                        }
                        routing.rules.push(rule);
                    }
                    Err(err) => {
                        if options.strict_rules {
                            return Err(err).context(format!("rule {}", i + 1));
                        }
                        warnings.push(format!("跳过规则 {}: {err}", i + 1));
                    }
                }
            }
            if !matched {
                warnings.push("没有可转换的 MATCH，未匹配流量默认 block".into());
            }
        }
        _ => bail!("不支持的 mode: {mode}"),
    }
    let has_geoip = routing
        .rules
        .iter()
        .any(|rule| rule.kind == "geoip" && rule.value != "LAN");
    let custom_geoip = routing
        .rules
        .iter()
        .any(|rule| rule.kind == "geoip" && rule.value != "LAN" && rule.value.len() != 2)
        || routing
            .rule_sets
            .values()
            .filter(|set| set.behavior == "classical")
            .any(|set| {
                set.payload.iter().any(|item| {
                    astra_model::config::ruleset::parse_classical(item).is_ok_and(|rule| {
                        rule.kind == "geoip" && rule.value != "LAN" && rule.value.len() != 2
                    })
                })
            });
    let geox = get(&root, "geox-url");
    let use_dat = yes(&root, "geodata-mode")
        || (s(geox, "mmdb").is_none() && (custom_geoip || s(geox, "geoip").is_some()));
    // An explicit local database must not be replaced by a remote source.
    if options.geoip_database.is_none() {
        routing.geoip_url = s(geox, if use_dat { "geoip" } else { "mmdb" });
    }
    if routing.geoip_database.is_none()
        && (has_geoip
            || routing.geoip_url.is_some()
            || routing
                .rule_sets
                .values()
                .any(|set| set.behavior == "classical"))
    {
        let filename = if use_dat { "geoip.dat" } else { "Country.mmdb" };
        let local = astra_model::config::resolve(&options.base_dir, filename);
        routing.geoip_database = Some(if routing.geoip_url.is_some() {
            format!("geoip/{filename}")
        } else if use_dat && !local.is_file() {
            routing.geoip_url = Some(
                "https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/geoip.dat"
                    .into(),
            );
            "geoip/geoip.dat".into()
        } else {
            local.to_string_lossy().into_owned()
        });
        if has_geoip && routing.geoip_url.is_none() {
            warnings.push(format!(
                "GEOIP 默认读取源配置旁的 {filename}，可用 --geoip-db 指定 MMDB 或 geoip.dat"
            ));
        }
    }
    let needs_geosite = routing.rules.iter().any(|r| r.kind == "geosite")
        || routing
            .rule_sets
            .values()
            .any(|source| source.behavior == "classical");
    if routing.geosite_database.is_none() && (needs_geosite || routing.geosite_url.is_some()) {
        let local = astra_model::config::resolve(&options.base_dir, "geosite.dat");
        if routing.geosite_url.is_none() && local.is_file() {
            routing.geosite_database = Some(local.to_string_lossy().into_owned());
        } else {
            routing.geosite_database = Some("geosite/geosite.dat".into());
            if routing.geosite_url.is_none() {
                routing.geosite_url=Some("https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/geosite.dat".into());
            }
        }
    }
    let chain_nodes: Vec<astra_model::config::protocol::OutboundConfig> = outbounds
        .iter()
        .cloned()
        .map(T::try_into)
        .collect::<std::result::Result<_, _>>()?;
    astra_model::chain::validate(
        &proxy_groups,
        &chain_nodes
            .into_iter()
            .map(|node| (node.tag().to_owned(), node))
            .collect(),
    )?;
    let node_count = outbounds.len();
    astra_model::groups::ensure_default(&mut proxy_groups, &nodes).map_err(anyhow::Error::msg)?;
    astra_model::groups::validate(&proxy_groups, &nodes).map_err(anyhow::Error::msg)?;
    for rule in &mut routing.rules {
        if rule.action.starts_with("proxy:") {
            rule.action = "proxy:PROXY".into();
        }
    }
    if routing.default_action.starts_with("proxy:") {
        routing.default_action = "proxy:PROXY".into();
    }
    let rule_count = routing.rules.len();
    if !proxy_groups.is_empty() {
        core.insert(
            "proxy_groups".into(),
            T::Table(format_proxy_groups_table(proxy_groups)?),
        );
    }
    Ok(ConvertedParts {
        core,
        outbounds,
        routing,
        warnings,
        node_count,
        rule_count,
    })
}

/// Extract inline `[[outbounds]]` from an existing `core.toml` into `NodesConfig` TOML
/// while preserving comments and formatting in `core.toml`.
pub fn split_nodes_from_core(core_toml: &str) -> Result<SplitNodesResult> {
    use toml_edit::{ArrayOfTables, DocumentMut, Item, Value};

    ensure!(
        core_toml.len() <= astra_model::config::NODES_DOCUMENT_LIMIT,
        "core configuration exceeds {} MiB",
        astra_model::config::NODES_DOCUMENT_LIMIT / (1024 * 1024)
    );
    let mut doc: DocumentMut = core_toml.parse().context("解析 core TOML 失败")?;
    let Some(removed) = doc.remove("outbounds") else {
        let parsed: astra_model::config::proxy::ProxyConfig =
            toml::from_str(core_toml).context("core 配置格式无效")?;
        parsed
            .validate_local()
            .context("core 配置校验失败")?;
        return Ok(SplitNodesResult {
            core_toml: core_toml.to_owned(),
            nodes_toml: String::new(),
            extracted: 0,
        });
    };

    let (extracted, nodes_toml) = match removed {
        Item::ArrayOfTables(mut aot) => {
            let count = aot.len();
            if count == 0 {
                (0, String::new())
            } else {
                if let Some(first) = aot.get_mut(0) {
                    if let Some(prefix) = first
                        .decor()
                        .prefix()
                        .and_then(|raw| raw.as_str())
                        .map(|s| s.trim_start_matches(['\r', '\n']).to_owned())
                    {
                        first.decor_mut().set_prefix(prefix);
                    }
                }
                let mut nodes_doc = DocumentMut::new();
                nodes_doc.insert("outbounds", Item::ArrayOfTables(aot));
                (count, nodes_doc.to_string())
            }
        }
        Item::Value(Value::Array(arr)) => {
            let count = arr.len();
            if count == 0 {
                (0, String::new())
            } else {
                let mut aot = ArrayOfTables::new();
                for value in arr {
                    let Value::InlineTable(inline) = value else {
                        bail!("outbounds 数组元素必须是表");
                    };
                    aot.push(inline.into_table());
                }
                let mut nodes_doc = DocumentMut::new();
                nodes_doc.insert("outbounds", Item::ArrayOfTables(aot));
                (count, nodes_doc.to_string())
            }
        }
        _ => bail!("core 配置中的 outbounds 必须是出站表数组"),
    };

    let nodes_cfg = astra_model::config::nodes::validate_nodes_text(&nodes_toml)
        .map_err(anyhow::Error::msg)
        .context("拆分后的 nodes 配置校验失败")?;
    let core_out = doc.to_string();
    ensure!(
        core_out.len() <= astra_model::config::DOCUMENT_LIMIT,
        "拆分后的 core 配置超过 1 MiB"
    );
    let parsed_core: astra_model::config::proxy::ProxyConfig =
        toml::from_str(&core_out).context("拆分后的 core 配置格式无效")?;
    parsed_core
        .validate_local()
        .context("拆分后的 core 配置校验失败")?;
    if parsed_core.node_files.is_empty() && parsed_core.subscriptions.is_empty() {
        let sourced: Vec<astra_model::config::SourcedOutbound<'_>> = nodes_cfg
            .outbounds
            .iter()
            .map(|outbound| astra_model::config::SourcedOutbound {
                outbound,
                source_label: "core.nodes.toml",
            })
            .collect();
        parsed_core
            .validate_resolved(&sourced)
            .context("拆分后的配置一致性校验失败")?;
    }

    Ok(SplitNodesResult {
        core_toml: core_out,
        nodes_toml,
        extracted,
    })
}

/// Migrate legacy profile fields in place; return whether the source needs rewriting.
pub fn normalize_core_fields(doc: &mut toml_edit::DocumentMut) -> Result<bool> {
    use std::net::{IpAddr, Ipv6Addr};
    use toml_edit::Item;
    let mut changed = doc.contains_key("subscription");
    subscription::migrate_legacy_source(doc)?;

    let Some(tun_item) = doc.get_mut("tun") else {
        return Ok(changed);
    };
    let Some(tun) = tun_item.as_table_like_mut() else {
        return Ok(changed);
    };
    let legacy_keys = [
        "auto_interface",
        "interface",
        "auto_gateway",
        "gateway",
        "gateway6",
    ];
    if !legacy_keys.iter().any(|k| tun.contains_key(k)) {
        return Ok(changed);
    }

    let automatic_iface = match tun.get("auto_interface") {
        Some(item) => Some(
            item.as_bool()
                .context("tun.auto_interface must be a boolean")?,
        ),
        None => None,
    };
    let legacy_iface = match tun.get("interface") {
        Some(item) => Some(
            item.as_str()
                .context("tun.interface must be a string")?
                .trim()
                .to_owned(),
        ),
        None => None,
    };
    let automatic_gw = match tun.get("auto_gateway") {
        Some(item) => Some(
            item.as_bool()
                .context("tun.auto_gateway must be a boolean")?,
        ),
        None => None,
    };
    let legacy_gw = match tun.get("gateway") {
        Some(item) => {
            let raw = item.as_str().context("tun.gateway must be a string")?.trim();
            if raw.is_empty() {
                None
            } else {
                Some(raw.parse::<IpAddr>().context("tun.gateway must be an IP address")?)
            }
        }
        None => None,
    };
    let legacy_gw6 = match tun.get("gateway6") {
        Some(item) => {
            let raw = item
                .as_str()
                .context("tun.gateway6 must be a string")?
                .trim();
            if raw.is_empty() {
                None
            } else {
                Some(
                    raw.parse::<Ipv6Addr>()
                        .context("tun.gateway6 must be an IPv6 address")?,
                )
            }
        }
        None => None,
    };

    if let Some(table) = tun_item.as_table_mut() {
        for key in legacy_keys {
            take_key_preserving_comments(table, key);
        }
        if table.is_empty() {
            // An empty dotted table has no keys to print. Keep the configured TUN section.
            table.set_dotted(false);
            table.set_implicit(false);
        }
    } else if let Some(table) = tun_item.as_table_like_mut() {
        for key in legacy_keys {
            table.remove(key);
        }
    }

    let migrated_iface = if automatic_iface == Some(true) {
        None
    } else {
        legacy_iface.filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case("auto"))
    };
    let mut migrated_gw4: Option<String> = None;
    let mut migrated_gw6: Option<String> = None;
    if automatic_gw != Some(true) {
        match legacy_gw {
            Some(IpAddr::V4(v4)) => migrated_gw4 = Some(v4.to_string()),
            Some(IpAddr::V6(v6)) => migrated_gw6 = Some(v6.to_string()),
            None => {}
        }
        if let Some(v6) = legacy_gw6 {
            migrated_gw6 = Some(v6.to_string());
        }
        if automatic_gw == Some(false) && migrated_gw4.is_none() && migrated_gw6.is_none() {
            migrated_gw4 = Some("none".to_owned());
        }
    }

    if migrated_iface.is_some() || migrated_gw4.is_some() || migrated_gw6.is_some() {
        let egress = doc
            .entry("egress")
            .or_insert_with(|| Item::Table(toml_edit::Table::new()));
        if let Some(table) = egress.as_table_like_mut() {
            if let Some(iface) = migrated_iface {
                if !table.contains_key("interface") {
                    table.insert("interface", toml_edit::value(iface));
                }
            }
            if let Some(gw4) = migrated_gw4 {
                if !table.contains_key("gateway") {
                    table.insert("gateway", toml_edit::value(gw4));
                }
            }
            if let Some(gw6) = migrated_gw6 {
                if !table.contains_key("gateway6") {
                    table.insert("gateway6", toml_edit::value(gw6));
                }
            }
        }
    }
    changed = true;
    Ok(changed)
}

/// Migrate legacy `proxy.toml` + `rule.toml` into `(core_toml, routing_toml)` while preserving comments.
pub fn merge_legacy(proxy_toml: &str, rule_toml: &str) -> Result<(String, String)> {
    let mut core: toml_edit::DocumentMut = proxy_toml.parse().context("解析 proxy TOML 失败")?;
    normalize_core_fields(&mut core)?;
    ensure!(
        !core.contains_key("routing"),
        "proxy 配置已包含 [routing]，请先移除后再迁移"
    );
    for key in [
        "rule_socket",
        "rule_file",
        "ipc_connections",
        "decision_timeout_ms",
    ] {
        take_key_preserving_comments(core.as_table_mut(), key);
    }
    let standalone = match take_key_preserving_comments(core.as_table_mut(), "standalone") {
        Some(item) => item
            .as_bool()
            .context("proxy 配置中的 standalone 必须是布尔值")?,
        None => false,
    };
    let standalone_outbound =
        match take_key_preserving_comments(core.as_table_mut(), "standalone_outbound") {
            Some(item) => Some(
                item.as_str()
                    .context("proxy 配置中的 standalone_outbound 必须是字符串")?
                    .to_owned(),
            ),
            None => None,
        };
    ensure!(
        standalone || standalone_outbound.is_none(),
        "standalone_outbound 需要同时设置 standalone = true"
    );

    let mut rule: toml_edit::DocumentMut = rule_toml.parse().context("解析 rule TOML 失败")?;
    take_key_preserving_comments(rule.as_table_mut(), "socket");
    take_key_preserving_comments(rule.as_table_mut(), "auto_start");
    if let Some(watch) = take_key_preserving_comments(rule.as_table_mut(), "watch_config") {
        let enabled = watch
            .as_bool()
            .context("rule 配置中的 watch_config 必须是布尔值")?;
        if enabled {
            let current = core
                .get("watch_config")
                .and_then(|item| item.as_bool())
                .unwrap_or(false);
            if !current {
                core.insert("watch_config", toml_edit::value(true));
            }
        }
    }

    let core_out = core.to_string();
    let parsed_core: astra_model::config::proxy::ProxyConfig =
        toml::from_str(&core_out).context("迁移后的 core 配置格式无效")?;
    if standalone {
        let action = if let Some(tag) = standalone_outbound {
            match tag.as_str() {
                "DIRECT" => "direct".to_owned(),
                "REJECT" => "block".to_owned(),
                _ => format!("proxy:{tag}"),
            }
        } else if !parsed_core.subscriptions.is_empty()
            && parsed_core.proxy_groups.contains_key("PROXY")
        {
            "proxy:PROXY".to_owned()
        } else if parsed_core.outbounds.len() == 1 {
            format!("proxy:{}", parsed_core.outbounds[0].tag())
        } else if parsed_core.outbounds.is_empty() && parsed_core.proxy_groups.len() == 1 {
            format!("proxy:{}", parsed_core.proxy_groups.keys().next().unwrap())
        } else if parsed_core.outbounds.is_empty() && parsed_core.proxy_groups.is_empty() {
            "direct".to_owned()
        } else {
            bail!("standalone 配置存在多个出站或代理组且未指定 standalone_outbound");
        };
        rule.remove("rules");
        rule.remove("rule_sets");
        rule["default_action"] = toml_edit::value(action);
    }
    let routing_out = rule.to_string();
    let parsed_routing: astra_model::config::routing::RoutingConfig =
        toml::from_str(&routing_out).context("迁移后的 routing 配置格式无效")?;
    parsed_core
        .validate_with_routing(Some(&parsed_routing))
        .context("迁移后的配置校验失败")?;
    parsed_routing
        .validate_structure()
        .context("迁移后的 routing 配置校验失败")?;
    parsed_routing
        .validate_actions(&parsed_core.outbounds, &parsed_core.proxy_groups)
        .context("迁移后的 routing 配置校验失败")?;
    Ok((core_out, routing_out))
}

fn take_key_preserving_comments(
    table: &mut toml_edit::Table,
    key: &str,
) -> Option<toml_edit::Item> {
    let comment = table
        .key(key)
        .and_then(|k| k.leaf_decor().prefix())
        .and_then(|raw| raw.as_str())
        .filter(|text| text.contains('#'))
        .map(str::to_owned);
    let next_key = table
        .iter()
        .skip_while(|(k, _)| *k != key)
        .nth(1)
        .map(|(k, _)| k.to_owned());
    let removed = table.remove(key)?;
    if let Some(comment) = comment {
        if let Some(next_key) = next_key {
            match table.get_mut(&next_key) {
                Some(toml_edit::Item::Table(sub)) => {
                    prepend_decor_prefix(sub.decor_mut(), &comment);
                    return Some(removed);
                }
                Some(toml_edit::Item::ArrayOfTables(arr)) => {
                    if let Some(first) = arr.get_mut(0) {
                        prepend_decor_prefix(first.decor_mut(), &comment);
                        return Some(removed);
                    }
                }
                _ => {
                    if let Some(mut next) = table.key_mut(&next_key) {
                        prepend_decor_prefix(next.leaf_decor_mut(), &comment);
                        return Some(removed);
                    }
                }
            }
        }
        prepend_decor_prefix(table.decor_mut(), &comment);
    }
    Some(removed)
}

fn prepend_decor_prefix(decor: &mut toml_edit::Decor, comment: &str) {
    let existing = decor.prefix().and_then(|raw| raw.as_str()).unwrap_or("");
    decor.set_prefix(format!("{comment}{existing}"));
}

fn parse_rule(parts: &[&str]) -> Result<(String, String)> {
    ensure!(
        parts.len() == 3 || (parts.len() == 4 && parts[3] == "no-resolve"),
        "不支持的规则参数"
    );
    let classical = if parts.len() == 4 {
        format!("{},{},{}", parts[0], parts[1], parts[3])
    } else {
        format!("{},{}", parts[0], parts[1])
    };
    let matcher = astra_model::config::ruleset::parse_classical(&classical)?;
    Ok((matcher.kind, matcher.value))
}
