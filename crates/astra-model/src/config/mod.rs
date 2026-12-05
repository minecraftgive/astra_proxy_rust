//! Shared configuration declarations and pure validation.
pub mod dns;
pub mod nodes;
pub mod protocol;
pub mod proxy;
pub mod routing;
pub mod ruleset;
pub mod server;
pub mod subscription;

pub use nodes::nodes_template;
pub use proxy::SourcedOutbound;
/// Empty editor fields or "inherit" have the same meaning as an omitted per-group interface.
pub(crate) fn optional_interface<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    use serde::Deserialize;
    Ok(Option::<String>::deserialize(deserializer)?
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case("inherit")))
}
/// Input URLs cannot carry credentials or use non-HTTP transports.
pub fn validate_remote_url(value: &str) -> anyhow::Result<url::Url> {
    let url = url::Url::parse(value).map_err(|_| anyhow::anyhow!("invalid resource URL"))?;
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none(),
        "resource URL requires HTTP(S) without URL credentials"
    );
    Ok(url)
}

pub fn resolve(base: &std::path::Path, path: &str) -> std::path::PathBuf {
    let path = std::path::Path::new(path);
    if path.is_absolute() {
        path.into()
    } else {
        base.join(path)
    }
}

pub fn validate_redirect(from: &str, to: &str) -> anyhow::Result<()> {
    let target = validate_remote_url(to)?;
    anyhow::ensure!(
        !from.starts_with("https://") || target.scheme() == "https",
        "redirect from HTTPS to plain HTTP refused"
    );
    Ok(())
}

pub const DOCUMENT_LIMIT: usize = 1024 * 1024;
pub const NODES_DOCUMENT_LIMIT: usize = 2 * 1024 * 1024;
pub const MAX_NODE_FILES: usize = 32;
pub const MAX_MERGED_OUTBOUNDS: usize = 4096;

pub(crate) fn companion_path_for(config_path: &std::path::Path, suffix: &str) -> std::path::PathBuf {
    if config_path.extension().and_then(|e| e.to_str()) == Some("toml") {
        if let Some(stem) = config_path.file_stem() {
            let mut name = stem.to_os_string();
            name.push(suffix);
            return config_path.with_file_name(name);
        }
    }
    let mut name = config_path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    if name.is_empty() {
        let mut full = config_path.as_os_str().to_os_string();
        full.push(suffix);
        return std::path::PathBuf::from(full);
    }
    name.push(suffix);
    config_path.with_file_name(name)
}

pub fn template(kind: crate::CoreKind) -> String {
    match kind {
        crate::CoreKind::Core => "auto_start = false\nsocks5_listen = \"127.0.0.1:1080\"\n",
        crate::CoreKind::Server => "auto_start = false\n\n[[listeners]]\ntag = \"socks\"\nprotocol = \"socks5\"\nlisten = \"127.0.0.1:1080\"\n[[listeners.users]]\nname = \"user\"\npassword = \"change-me\"\n",
    }
    .into()
}

pub fn routing_template() -> String {
    "default_action = \"proxy:PROXY\"\n".into()
}

pub fn routing_template_for(core_text: &str) -> String {
    routing_template_for_bundle(core_text, false)
}

pub fn routing_template_for_bundle(core_text: &str, has_external_nodes: bool) -> String {
    if !has_external_nodes
        && toml::from_str::<proxy::ProxyConfig>(core_text).is_ok_and(|config| {
            config.outbounds.is_empty()
                && config.proxy_groups.is_empty()
                && config.subscriptions.is_empty()
        })
    {
        "default_action = \"direct\"\n".into()
    } else {
        routing_template()
    }
}

pub fn validate_core_text(kind: crate::CoreKind, text: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    anyhow::ensure!(text.len() <= DOCUMENT_LIMIT, "configuration exceeds 1 MiB");
    match kind {
        crate::CoreKind::Core => {
            toml::from_str::<proxy::ProxyConfig>(text)
                .context("invalid TOML configuration")?
                .validate_structure()?;
        }
        crate::CoreKind::Server => {
            toml::from_str::<server::Config>(text)
                .context("invalid TOML configuration")?
                .validate_structure()?;
        }
    }
    Ok(())
}

pub fn validate_routing_text(text: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    anyhow::ensure!(text.len() <= DOCUMENT_LIMIT, "configuration exceeds 1 MiB");
    let config: routing::RoutingConfig =
        toml::from_str(text).context("invalid routing TOML configuration")?;
    config.validate_structure()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_parse_and_validate_structure() {
        for kind in [crate::CoreKind::Core, crate::CoreKind::Server] {
            validate_core_text(kind, &template(kind)).unwrap();
        }
        let core_text = template(crate::CoreKind::Core);
        assert!(!core_text.contains("[[outbounds]]"));
        let nodes_cfg = nodes::validate_nodes_text(nodes_template()).unwrap();
        let routing_text = routing_template_for_bundle(&core_text, !nodes_cfg.outbounds.is_empty());
        assert!(routing_text.contains("\"proxy:PROXY\""));
        validate_routing_text(&routing_text).unwrap();

        let core_cfg: proxy::ProxyConfig = toml::from_str(&core_text).unwrap();
        let routing_cfg: routing::RoutingConfig = toml::from_str(&routing_text).unwrap();
        let sourced: Vec<SourcedOutbound<'_>> = nodes_cfg
            .outbounds
            .iter()
            .map(|outbound| SourcedOutbound {
                outbound,
                source_label: "core.nodes.toml",
            })
            .collect();
        core_cfg
            .validate_resolved_with_routing(&sourced, Some(&routing_cfg))
            .unwrap();

        validate_routing_text(&routing_template()).unwrap();
        assert!(routing_template_for(&core_text).contains("\"direct\""));
        assert!(routing_template_for("socks5_listen = \"127.0.0.1:1080\"\n").contains("\"direct\""));
        assert!(routing_template_for(
            "socks5_listen = \"127.0.0.1:1080\"\n[[outbounds]]\ntag = \"n\"\nkind = \"socks5\"\nserver = \"127.0.0.1:7890\"\n"
        )
        .contains("\"proxy:PROXY\""));
        assert!(validate_core_text(crate::CoreKind::Core, "[[").is_err());
        assert!(
            validate_core_text(crate::CoreKind::Core, &" ".repeat(DOCUMENT_LIMIT + 1),).is_err()
        );
    }
}
