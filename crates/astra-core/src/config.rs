use anyhow::{Context, Result};
use std::{collections::HashMap, path::PathBuf};

pub use astra_ipc::management::v2::NodeSourceKind;
pub use astra_model::config::{proxy::ProxyConfig, SourcedOutbound};
pub use astra_protocols::config::OutboundConfig;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSource {
    pub path: PathBuf,
    pub base_dir: PathBuf,
    pub text: String,
    pub kind: NodeSourceKind,
}

pub trait ProxyConfigExt {
    #[cfg(test)]
    fn validate(&self) -> Result<HashMap<String, OutboundConfig>>;
    #[cfg(test)]
    fn validate_with_routing(
        &self,
        routing: Option<&astra_model::config::routing::RoutingConfig>,
    ) -> Result<HashMap<String, OutboundConfig>>;
    fn validate_resolved_with_routing(
        &self,
        resolved_outbounds: &[SourcedOutbound<'_>],
        routing: Option<&astra_model::config::routing::RoutingConfig>,
    ) -> Result<HashMap<String, OutboundConfig>>;
}

fn validate_runtime_constraints(config: &ProxyConfig) -> Result<()> {
    crate::mode_config::validate(config)?;
    anyhow::ensure!(
        config.max_connections <= tokio::sync::Semaphore::MAX_PERMITS,
        "invalid connection limits"
    );
    for (name, group) in &config.proxy_groups {
        if group.mode != astra_model::groups::Mode::Select {
            crate::proxy::groups::test_uri(&group.url)
                .with_context(|| format!("proxy group {name}"))?;
        }
    }
    Ok(())
}

impl ProxyConfigExt for ProxyConfig {
    #[cfg(test)]
    fn validate(&self) -> Result<HashMap<String, OutboundConfig>> {
        ProxyConfigExt::validate_with_routing(self, None)
    }

    #[cfg(test)]
    fn validate_with_routing(
        &self,
        routing: Option<&astra_model::config::routing::RoutingConfig>,
    ) -> Result<HashMap<String, OutboundConfig>> {
        let map = ProxyConfig::validate_with_routing(self, routing)?;
        validate_runtime_constraints(self)?;
        Ok(map)
    }

    fn validate_resolved_with_routing(
        &self,
        resolved_outbounds: &[SourcedOutbound<'_>],
        routing: Option<&astra_model::config::routing::RoutingConfig>,
    ) -> Result<HashMap<String, OutboundConfig>> {
        let map = ProxyConfig::validate_resolved_with_routing(self, resolved_outbounds, routing)?;
        validate_runtime_constraints(self)?;
        Ok(map)
    }
}

#[cfg(test)]
#[path = "test/config_inbound_acl_test.rs"]
mod inbound_acl_tests;
