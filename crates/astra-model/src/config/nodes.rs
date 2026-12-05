use super::protocol::OutboundConfig;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct NodesConfig {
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
}
