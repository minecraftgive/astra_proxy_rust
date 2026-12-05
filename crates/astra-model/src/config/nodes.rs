use super::protocol::OutboundConfig;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct NodesConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<super::subscription::Subscription>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub proxy_groups: std::collections::BTreeMap<String, crate::groups::Group>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outbounds: Vec<OutboundConfig>,
}

impl NodesConfig {
    /// Pure intra-file validation for standalone `.nodes.toml` documents.
    pub fn validate_local(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.outbounds.len() <= super::MAX_MERGED_OUTBOUNDS,
            "at most {} outbounds are allowed per node file",
            super::MAX_MERGED_OUTBOUNDS
        );
        super::proxy::validate_outbounds_local(&self.outbounds)?;
        if let Some(sub) = &self.subscription {
            sub.validate()?;
        }
        let outbound_tags: std::collections::HashSet<String> = self
            .outbounds
            .iter()
            .map(|ob| ob.tag().to_owned())
            .collect();
        crate::groups::validate_nodes_groups(
            &self.proxy_groups,
            &outbound_tags,
            self.subscription.is_some(),
        )
        .map_err(anyhow::Error::msg)?;
        Ok(())
    }
}

/// Companion node file path (`foo.toml` -> `foo.nodes.toml`, otherwise appends `.nodes.toml`).
pub fn nodes_path_for(config_path: &Path) -> PathBuf {
    super::companion_path_for(config_path, ".nodes.toml")
}

/// Clean starter template for standalone companion `.nodes.toml` files.
pub fn nodes_template() -> &'static str {
    "[[outbounds]]\ntag = \"node\"\nkind = \"socks5\"\nserver = \"127.0.0.1:7890\"\n"
}

/// Parse and locally validate a standalone node file document.
pub fn validate_nodes_text(text: &str) -> Result<NodesConfig, String> {
    if text.len() > super::NODES_DOCUMENT_LIMIT {
        return Err(format!(
            "nodes configuration exceeds {} MiB",
            super::NODES_DOCUMENT_LIMIT / (1024 * 1024)
        ));
    }
    let config: NodesConfig =
        toml::from_str(text).map_err(|err| format!("invalid nodes TOML configuration: {err}"))?;
    config.validate_local().map_err(|err| err.to_string())?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nodes_path_for_replaces_toml_extension_or_appends_suffix() {
        assert_eq!(
            nodes_path_for(Path::new("/dir/core.toml")),
            Path::new("/dir/core.nodes.toml")
        );
        assert_eq!(
            nodes_path_for(Path::new("core.toml")),
            Path::new("core.nodes.toml")
        );
        assert_eq!(
            nodes_path_for(Path::new("/dir/example.core.toml")),
            Path::new("/dir/example.core.nodes.toml")
        );
        assert_eq!(
            nodes_path_for(Path::new("/dir/core")),
            Path::new("/dir/core.nodes.toml")
        );
    }

    #[test]
    fn validate_nodes_text_checks_size_syntax_unknown_fields_and_duplicates() {
        let parsed = validate_nodes_text(nodes_template()).unwrap();
        assert_eq!(parsed.outbounds.len(), 1);
        assert_eq!(parsed.outbounds[0].tag(), "node");

        assert!(validate_nodes_text("").unwrap().outbounds.is_empty());

        let oversized = "#".repeat(super::super::NODES_DOCUMENT_LIMIT + 1);
        assert!(validate_nodes_text(&oversized)
            .unwrap_err()
            .contains("exceeds"));

        assert!(validate_nodes_text("socks5_listen = '127.0.0.1:1080'\n").is_err());

        let dup = "\
[[outbounds]]
tag = 'dup'
kind = 'socks5'
server = '127.0.0.1:1080'

[[outbounds]]
tag = 'dup'
kind = 'http'
server = '127.0.0.1:1081'
";
        assert!(validate_nodes_text(dup)
            .unwrap_err()
            .contains("duplicate outbound tag"));

        let half_auth = "\
[[outbounds]]
tag = 'bad'
kind = 'socks5'
server = '127.0.0.1:1080'
username = 'only-user'
";
        assert!(validate_nodes_text(half_auth)
            .unwrap_err()
            .contains("both username and password"));
    }

    #[test]
    fn nodes_config_supports_subscription_and_local_proxy_groups_validation() {
        let valid_with_groups = r#"
[proxy_groups.PROXY]
mode = "select"
members = ["AUTO", "node-a", "external-node"]

[proxy_groups.AUTO]
mode = "fallback"
members = ["node-a", "external-node"]
interval = 60

[[outbounds]]
tag = "node-a"
kind = "socks5"
server = "127.0.0.1:1080"
"#;
        let parsed = validate_nodes_text(valid_with_groups).unwrap();
        assert_eq!(parsed.proxy_groups.len(), 2);
        assert_eq!(parsed.proxy_groups["AUTO"].interval, 60);
        assert!(parsed.subscription.is_none());

        // Subscription file allows empty non-Relay group members before first fetch.
        let sub_empty_group = r#"
[subscription]
url = "https://example.com/sub"

[proxy_groups.hk]
mode = "select"
"#;
        let parsed_sub = validate_nodes_text(sub_empty_group).unwrap();
        assert!(parsed_sub.subscription.is_some());
        assert!(parsed_sub.proxy_groups["hk"].members.is_empty());

        // Without file subscription or include_all, empty members are rejected.
        let empty_without_sub = r#"
[proxy_groups.hk]
mode = "select"
"#;
        assert!(validate_nodes_text(empty_without_sub).is_err());

        // Relay group requires explicit members even when file has [subscription].
        let empty_relay = r#"
[subscription]
url = "https://example.com/sub"

[proxy_groups.chain]
mode = "relay"
"#;
        assert!(validate_nodes_text(empty_relay).is_err());

        // DIRECT and REJECT cannot be redefined in .nodes.toml.
        for builtin in ["DIRECT", "REJECT"] {
            let bad = format!(
                "[proxy_groups.{builtin}]\nmode = \"select\"\nmembers = [\"{builtin}\"]\n"
            );
            assert!(validate_nodes_text(&bad).is_err(), "{builtin}");
        }

        // Group name cannot collide with an outbound tag in the same file.
        let collision = r#"
[proxy_groups.edge]
mode = "select"
members = ["DIRECT"]

[[outbounds]]
tag = "edge"
kind = "socks5"
server = "127.0.0.1:1080"
"#;
        assert!(validate_nodes_text(collision).is_err());

        // Invalid group name length/control chars, invalid interval, invalid subscription, or cycle fail.
        let long_name = "x".repeat(65);
        assert!(validate_nodes_text(&format!(
            "[proxy_groups.{long_name}]\nmode = \"select\"\ninclude_all = true\n"
        ))
        .is_err());
        assert!(validate_nodes_text(
            "[proxy_groups.auto]\nmode = \"auto\"\ninterval = 0\ninclude_all = true\n"
        )
        .is_err());
        assert!(validate_nodes_text("[subscription]\nurl = \"ftp://bad\"\n").is_err());
        assert!(validate_nodes_text(
            "[proxy_groups.a]\nmembers = [\"b\"]\n[proxy_groups.b]\nmembers = [\"a\"]\n"
        )
        .is_err());
    }
}
