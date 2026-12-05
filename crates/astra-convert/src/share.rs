//! Node share links are credentials: never include the original URI in errors.
use crate::{
    disambiguate_node_tag, extract_nodes_from_yaml, node, subscription::diagnostics, Converted,
    ConvertedNodes, Options,
};
pub mod export;
mod other;
use anyhow::{bail, ensure, Context, Result};
pub use export::export_node;
use serde_yaml::{Mapping, Value as Y};
use std::collections::{BTreeMap, HashSet};

const SHARE_SCHEMES: &[&str] = &[
    "vless://",
    "vmess://",
    "trojan://",
    "ss://",
    "tuic://",
    "hysteria2://",
    "hy2://",
    "socks://",
    "socks5://",
];

fn normalize_newlines(input: &str) -> String {
    input.replace("\r\n", "\n").replace('\r', "\n")
}

fn unwrap_quotes(input: &str) -> &str {
    let trim = |c: char| c.is_whitespace() || c == '\u{feff}';
    let input = input.trim_matches(trim);
    for (open, close) in [('"', '"'), ('\'', '\''), ('“', '”'), ('‘', '’')] {
        if let Some(inner) = input.strip_prefix(open).and_then(|s| s.strip_suffix(close)) {
            // Unwrap a whole pasted batch, but leave individually quoted lines
            // for the per-line pass. Never alter quotes encoded inside a URI.
            if !inner.contains([open, close]) {
                return inner.trim_matches(trim);
            }
        }
    }
    input
}

fn normalize_input(input: &str) -> String {
    let normalized = normalize_newlines(input);
    unwrap_quotes(&normalized).to_owned()
}

fn starts_with_share_scheme(s: &str) -> bool {
    SHARE_SCHEMES.iter().any(|scheme| {
        s.get(..scheme.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
    })
}

fn normalize_scheme_prefix(s: &str) -> String {
    for scheme in SHARE_SCHEMES {
        if let Some(prefix) = s.get(..scheme.len()) {
            if prefix.eq_ignore_ascii_case(scheme) && prefix != *scheme {
                return format!("{scheme}{}", &s[scheme.len()..]);
            }
        }
    }
    s.to_owned()
}

fn split_line_share_tokens(line: &str) -> Vec<String> {
    let line = unwrap_quotes(line);
    if line.is_empty() || line.starts_with('#') {
        return Vec::new();
    }
    let mut tokens = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < line.len() {
        let ch = line[i..].chars().next().unwrap();
        let next_i = i + ch.len_utf8();
        if ch.is_whitespace() {
            if let Some(rel) = line[next_i..].find(|c: char| !c.is_whitespace()) {
                let next_tok_start = next_i + rel;
                let rest = &line[next_tok_start..];
                let rest_unquoted = rest.strip_prefix(['"', '\'', '“', '‘']).unwrap_or(rest);
                if starts_with_share_scheme(rest_unquoted) && !line[start..i].trim().is_empty() {
                    let piece = unwrap_quotes(&line[start..i]);
                    if !piece.is_empty() {
                        tokens.push(normalize_scheme_prefix(piece));
                    }
                    start = next_tok_start;
                    i = next_tok_start;
                    continue;
                }
            }
        }
        i = next_i;
    }
    let tail = unwrap_quotes(&line[start..]);
    if !tail.is_empty() {
        tokens.push(normalize_scheme_prefix(tail));
    }
    tokens
}

fn direct_share(input: &str) -> bool {
    let input = normalize_input(input);
    for line in input.split('\n') {
        let tokens = split_line_share_tokens(line);
        if let Some(first) = tokens.first() {
            return starts_with_share_scheme(first);
        }
    }
    false
}
pub fn is_share(input: &str) -> bool {
    let input = normalize_input(input);
    direct_share(&input)
        || (input.len() <= 8 * 1024 * 1024
            && !input.contains("://")
            && other::unbase(&input).is_ok_and(|v| direct_share(&v)))
}
fn decode(value: &str) -> Result<String> {
    Ok(percent_encoding::percent_decode_str(value)
        .decode_utf8()
        .context("share link contains invalid UTF-8")?
        .into_owned())
}
fn put(map: &mut Mapping, key: &str, value: impl Into<String>) {
    map.insert(Y::String(key.into()), Y::String(value.into()));
}
pub fn convert_links(input: &str, options: &Options) -> Result<Converted> {
    let parsed = parse_links_to_yaml(input)?;
    let mut converted = crate::convert(&parsed.yaml, options)?;
    ensure!(
        converted.nodes == parsed.expected_nodes,
        "share link contains an unsupported or invalid node"
    );
    converted.warnings = parsed.warnings;
    if parsed.spider_fallback {
        converted
            .warnings
            .push("已导入 REALITY 节点；默认 spx=/ 未应用，当前内核不支持 HTTP spider 回退".into());
    }
    Ok(converted)
}

/// Convert share links into clean `NodesConfig` TOML (`[[outbounds]]` only) without synthetic listeners.
pub fn convert_links_nodes(input: &str, _options: &Options) -> Result<ConvertedNodes> {
    let parsed = parse_links_to_yaml(input)?;
    let mut converted = extract_nodes_from_yaml(&parsed.yaml, true)?;
    ensure!(
        converted.nodes == parsed.expected_nodes,
        "share link contains an unsupported or invalid node"
    );
    converted.warnings = parsed.warnings;
    if parsed.spider_fallback {
        converted
            .warnings
            .push("已导入 REALITY 节点；默认 spx=/ 未应用，当前内核不支持 HTTP spider 回退".into());
    }
    Ok(converted)
}

struct ParsedShareLinks {
    yaml: String,
    expected_nodes: usize,
    spider_fallback: bool,
    warnings: Vec<String>,
}

fn parse_vless(value: &str) -> Result<(Y, bool)> {
    let mut spider_fallback = false;
    let url = url::Url::parse(value).map_err(|_| anyhow::anyhow!("invalid share link"))?;
    ensure!(url.scheme() == "vless", "only vless:// links are supported");
    ensure!(
        url.password().is_none() && matches!(url.path(), "" | "/"),
        "invalid VLESS authority or path"
    );
    let uuid = decode(url.username())?;
    let parsed_uuid = uuid::Uuid::parse_str(&uuid).context("invalid VLESS UUID")?;
    ensure!(!parsed_uuid.is_nil(), "VLESS UUID must not be nil");
    let host = url
        .host_str()
        .context("missing VLESS server")?
        .trim_matches(['[', ']']);
    let port = url
        .port()
        .filter(|p| *p != 0)
        .context("missing nonzero VLESS port")?;
    let mut query = BTreeMap::new();
    for (key, value) in url.query_pairs() {
        ensure!(
            query.insert(key.into_owned(), value.into_owned()).is_none(),
            "duplicate share parameter"
        );
    }
    let allowed = [
        "encryption",
        "flow",
        "security",
        "sni",
        "serverName",
        "pcs",
        "fp",
        "pbk",
        "sid",
        "alpn",
        "type",
        "path",
        "host",
        "mode",
        "serviceName",
        "allowInsecure",
        "headerType",
        "spx",
    ];
    ensure!(
        query.keys().all(|k| allowed.contains(&k.as_str())),
        "unsupported share parameter"
    );
    let param = |key: &str, default: &str| query.get(key).cloned().unwrap_or_else(|| default.into());
    ensure!(
        matches!(param("headerType", "none").as_str(), "" | "none"),
        "VLESS header obfuscation is not supported"
    );
    ensure!(
        matches!(param("allowInsecure", "0").as_str(), "0" | "false"),
        "insecure TLS share links are not supported"
    );
    let security = param("security", "none");
    ensure!(
        matches!(security.as_str(), "none" | "tls" | "reality"),
        "unsupported VLESS security"
    );
    if let Some(spx) = query.get("spx") {
        ensure!(security == "reality", "spx requires security=reality");
        ensure!(
            matches!(spx.as_str(), "" | "/"),
            "custom REALITY spider paths are not supported"
        );
        // The native REALITY handshake has no HTTP spider fallback.
        // Accept the default path exported by clients, without mapping
        // it to transport.path (which has a different meaning).
        spider_fallback |= !spx.is_empty();
    }
    ensure!(
        security != "none"
            || !query.keys().any(|k| matches!(
                k.as_str(),
                "sni" | "serverName" | "pcs" | "fp" | "pbk" | "sid" | "alpn"
            )),
        "TLS parameters require TLS or REALITY"
    );
    let mut node = Mapping::new();
    put(
        &mut node,
        "name",
        match url.fragment() {
            Some(name) if !name.is_empty() => decode(name)?,
            _ => format!("{host}:{port}"),
        },
    );
    put(&mut node, "type", "vless");
    put(&mut node, "server", host);
    node.insert(Y::String("port".into()), Y::Number(port.into()));
    put(&mut node, "uuid", uuid);
    put(&mut node, "encryption", param("encryption", "none"));
    if let Some(flow) = query.get("flow") {
        put(&mut node, "flow", flow);
    }
    if security != "none" {
        node.insert(Y::String("tls".into()), Y::Bool(true));
        put(
            &mut node,
            "servername",
            param("sni", &param("serverName", host)),
        );
        if let Some(pin) = query.get("pcs") {
            ensure!(
                pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid SHA-256 certificate pin"
            );
            put(&mut node, "fingerprint", pin);
        }
        if let Some(fp) = query.get("fp") {
            put(&mut node, "client-fingerprint", fp);
        }
        ensure!(
            !query.contains_key("alpn"),
            "custom ALPN is not supported by the converter"
        );
        if security == "reality" {
            let mut reality = Mapping::new();
            put(
                &mut reality,
                "public-key",
                query.get("pbk").context("REALITY requires pbk")?,
            );
            if let Some(sid) = query.get("sid") {
                put(&mut reality, "short-id", sid);
            }
            node.insert(Y::String("reality-opts".into()), Y::Mapping(reality));
        } else {
            ensure!(
                !query.contains_key("pbk") && !query.contains_key("sid"),
                "REALITY parameters require security=reality"
            );
        }
    }
    let transport = param("type", "tcp");
    let opts = match transport.as_str() {
        "tcp" => None,
        "xhttp" => Some("xhttp-opts"),
        "ws" => Some("ws-opts"),
        "grpc" => Some("grpc-opts"),
        "httpupgrade" | "http-upgrade" => Some("http-upgrade-opts"),
        _ => anyhow::bail!("unsupported VLESS transport"),
    };
    put(&mut node, "network", &transport);
    if let Some(opts) = opts {
        let mut values = Mapping::new();
        for (key, target) in [
            ("path", "path"),
            ("host", "host"),
            ("mode", "mode"),
            ("serviceName", "grpc-service-name"),
        ] {
            if let Some(value) = query.get(key) {
                put(&mut values, target, value);
            }
        }
        node.insert(Y::String(opts.into()), Y::Mapping(values));
    }
    Ok((Y::Mapping(node), spider_fallback))
}

fn parse_links_to_yaml(input: &str) -> Result<ParsedShareLinks> {
    ensure!(input.len() <= 8 * 1024 * 1024, "share input exceeds 8 MiB");
    let input = normalize_input(input);
    let decoded;
    let input = if !direct_share(&input) && !input.contains("://") {
        decoded = normalize_input(&other::unbase(&input)?);
        decoded.as_str()
    } else {
        input.as_str()
    };
    let mut items = Vec::new();
    for (line, raw_line) in input.split('\n').enumerate() {
        for token in split_line_share_tokens(raw_line) {
            items.push((line + 1, token));
        }
    }
    ensure!(!items.is_empty(), "no share links");
    let total_items = items.len();
    let mut nodes = Vec::new();
    let mut used_names = HashSet::new();
    let mut warnings = Vec::new();
    let mut spider_fallback = false;
    let mut skipped_count = 0usize;
    let mut first_error: Option<String> = None;

    for (line_no, value) in items {
        let parsed = (|| -> Result<(Mapping, bool)> {
            let (parsed_val, link_spider) = if value.starts_with("vless://") {
                parse_vless(&value)?
            } else {
                (other::parse(&value)?, false)
            };
            let mut map = parsed_val
                .as_mapping()
                .cloned()
                .context("invalid share node")?;
            let mut probe_map = map.clone();
            probe_map.insert(Y::String("name".into()), Y::String("probe".into()));
            let mut probe_warnings = Vec::new();
            node(&Y::Mapping(probe_map), &mut probe_warnings)?;
            let raw_name = map
                .get(Y::String("name".into()))
                .and_then(Y::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("node")
                .to_owned();
            let (final_name, rename_warning) = disambiguate_node_tag(&raw_name, &used_names);
            map.insert(Y::String("name".into()), Y::String(final_name.clone()));
            used_names.insert(final_name);
            if let Some(w) = rename_warning {
                warnings.push(w);
            }
            Ok((map, link_spider))
        })();

        match parsed {
            Ok((map, link_spider)) => {
                nodes.push(Y::Mapping(map));
                spider_fallback |= link_spider;
                ensure!(nodes.len() <= 4096, "too many share links");
            }
            Err(err) => {
                if total_items == 1 {
                    return Err(err).with_context(|| format!("share link line {line_no}"));
                }
                let reason = diagnostics::error(&err);
                if first_error.is_none() {
                    first_error = Some(reason.clone());
                }
                skipped_count += 1;
                warnings.push(format!("第 {line_no} 行分享链接已跳过：{reason}"));
            }
        }
    }

    if nodes.is_empty() {
        bail!(
            "未能导入任何有效分享链接（已跳过 {} 条）：{}",
            skipped_count,
            first_error.unwrap_or_else(|| "invalid share links".into())
        );
    }

    let expected_nodes = nodes.len();
    let mut root = Mapping::new();
    root.insert(Y::String("proxies".into()), Y::Sequence(nodes));
    Ok(ParsedShareLinks {
        yaml: serde_yaml::to_string(&root)?,
        expected_nodes,
        spider_fallback,
        warnings,
    })
}
