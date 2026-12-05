use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Subscription {
    pub url: String,
    pub interval: u64,
    pub user_agent: String,
    /// Proxy group or outbound used by Proxy Core for subscription downloads.
    pub proxy: String,
    pub import_groups: bool,
    pub managed_nodes: Vec<String>,
    pub managed_groups: Vec<String>,
}
impl Default for Subscription {
    fn default() -> Self {
        Self {
            url: String::new(),
            interval: 3600,
            user_agent: "mihomo/1.19.0".into(),
            proxy: "PROXY".into(),
            import_groups: false,
            managed_nodes: vec![],
            managed_groups: vec![],
        }
    }
}
impl Subscription {
    pub fn validate(&self) -> Result<()> {
        crate::config::validate_remote_url(&self.url)?;
        ensure!(
            !self.proxy.trim().is_empty() && !self.proxy.contains(['\r', '\n']),
            "invalid subscription update proxy"
        );
        ensure!(
            (60..=604800).contains(&self.interval),
            "subscription interval must be 60..604800 seconds"
        );
        ensure!(
            !self.user_agent.is_empty()
                && self.user_agent.len() <= 256
                && !self.user_agent.contains(['\r', '\n']),
            "invalid subscription user agent"
        );
        Ok(())
    }
}

/// Pure subscription-only overlay entry persisted independently of user-authored config/node TOML.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct SubscriptionOverlay {
    pub url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outbounds: Vec<super::protocol::OutboundConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub groups: BTreeMap<String, crate::groups::Group>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub managed_nodes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub managed_groups: Vec<String>,
}

/// Pure-overlay subscription cache shared between `astra-core` and `astra-ipc`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SubscriptionOverlayCache {
    pub version: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub subscriptions: BTreeMap<String, SubscriptionOverlay>,
}

impl SubscriptionOverlayCache {
    pub const VERSION: u32 = 1;

    pub fn new(subscriptions: BTreeMap<String, SubscriptionOverlay>) -> Self {
        Self {
            version: Self::VERSION,
            subscriptions,
        }
    }
}

impl Default for SubscriptionOverlayCache {
    fn default() -> Self {
        Self::new(BTreeMap::new())
    }
}
