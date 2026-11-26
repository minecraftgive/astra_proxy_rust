//! Shared configuration declarations and pure validation.
pub mod dns;
pub mod protocol;
pub mod proxy;
pub mod routing;
pub mod ruleset;
pub mod server;
pub mod subscription;
/// Empty editor fields have the same meaning as an omitted interface.
pub(crate) fn optional_interface<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    use serde::Deserialize;
    Ok(Option::<String>::deserialize(deserializer)?.filter(|name| !name.trim().is_empty()))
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

pub fn template(kind: crate::CoreKind) -> String {
    match kind {
        crate::CoreKind::Core => "auto_start = false\nsocks5_listen = \"127.0.0.1:1080\"\n\n[[outbounds]]\ntag = \"node\"\nkind = \"socks5\"\nserver = \"127.0.0.1:7890\"\n",
        crate::CoreKind::Server => "auto_start = false\nmax_connections = 1024\nmax_udp_flows = 512\nallow_private_targets = false\n\n[[listeners]]\ntag = \"socks\"\nprotocol = \"socks5\"\nlisten = \"127.0.0.1:1080\"\n[[listeners.users]]\nname = \"user\"\npassword = \"change-me\"\n",
    }
    .into()
}

pub fn routing_template() -> String {
    "default_action = \"proxy:PROXY\"\ndirect_local = true\nrules = []\n".into()
}

pub fn routing_template_for(core_text: &str) -> String {
    let default_action = toml::from_str::<proxy::ProxyConfig>(core_text)
        .ok()
        .filter(|config| {
            config.outbounds.is_empty()
                && config.proxy_groups.is_empty()
                && config.subscriptions.is_empty()
        })
        .map_or("proxy:PROXY", |_| "direct");
    format!("default_action = \"{default_action}\"\ndirect_local = true\nrules = []\n")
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
        validate_routing_text(&routing_template()).unwrap();
        assert!(routing_template_for("socks5_listen = \"127.0.0.1:1080\"\n").contains("\"direct\""));
        assert!(routing_template_for(&template(crate::CoreKind::Core)).contains("\"proxy:PROXY\""));
        assert!(validate_core_text(crate::CoreKind::Core, "[[").is_err());
        assert!(
            validate_core_text(crate::CoreKind::Core, &" ".repeat(DOCUMENT_LIMIT + 1),).is_err()
        );
    }
}
