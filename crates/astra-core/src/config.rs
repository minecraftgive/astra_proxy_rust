use anyhow::{Context, Result};
use std::collections::HashMap;

pub use astra_protocols::config::OutboundConfig;

pub use astra_model::config::proxy::ProxyConfig;
pub trait ProxyConfigExt {
    #[cfg(test)]
    fn validate(&self) -> Result<HashMap<String, OutboundConfig>>;
    fn validate_with_routing(
        &self,
        routing: Option<&astra_model::config::routing::RoutingConfig>,
    ) -> Result<HashMap<String, OutboundConfig>>;
}
impl ProxyConfigExt for ProxyConfig {
    #[cfg(test)]
    fn validate(&self) -> Result<HashMap<String, OutboundConfig>> {
        ProxyConfigExt::validate_with_routing(self, None)
    }

    fn validate_with_routing(
        &self,
        routing: Option<&astra_model::config::routing::RoutingConfig>,
    ) -> Result<HashMap<String, OutboundConfig>> {
        let map = ProxyConfig::validate_with_routing(self, routing)?;
        anyhow::ensure!(
            crate::platform::PROCESS_BINDINGS_SUPPORTED || self.process_bindings.is_empty(),
            "process_bindings require the Windows capture backend"
        );
        crate::mode_config::validate(self)?;
        anyhow::ensure!(
            self.max_connections <= tokio::sync::Semaphore::MAX_PERMITS,
            "invalid connection limits"
        );
        for (name, group) in &self.proxy_groups {
            if group.mode != astra_model::groups::Mode::Select {
                crate::proxy::groups::test_uri(&group.url)
                    .with_context(|| format!("proxy group {name}"))?;
            }
        }
        Ok(map)
    }
}

#[cfg(test)]
#[path = "test/config_standalone_test.rs"]
mod standalone_tests;

#[cfg(test)]
#[path = "test/config_inbound_acl_test.rs"]
mod inbound_acl_tests;
