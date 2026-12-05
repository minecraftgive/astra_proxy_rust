use crate::management::v2::SubscriptionNodes;
use anyhow::{ensure, Result};
use astra_model::config::{
    subscription::SubscriptionOverlayCache, NODES_DOCUMENT_LIMIT,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::Path,
};

pub fn read(path: &Path) -> Result<BTreeMap<String, SubscriptionNodes>> {
    read_in(&astra_platform::storage::runtime_root()?, path)
}
pub fn read_in(root: &Path, path: &Path) -> Result<BTreeMap<String, SubscriptionNodes>> {
    let base = std::fs::read_to_string(path)?;
    ensure!(
        base.len() <= NODES_DOCUMENT_LIMIT,
        "Configuration exceeds {} MiB",
        NODES_DOCUMENT_LIMIT / (1024 * 1024)
    );
    let doc: toml::Table = toml::from_str(&astra_platform::config_migration::core(&base)?)?;
    let mut result = BTreeMap::new();
    let sources = doc
        .get("subscriptions")
        .and_then(toml::Value::as_table)
        .cloned()
        .unwrap_or_default();
    for (name, source) in &sources {
        let url = source
            .get("url")
            .and_then(toml::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let tags = source
            .get("managed_nodes")
            .and_then(toml::Value::as_array)
            .map(|v| {
                v.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        result.insert(name.clone(), SubscriptionNodes { url, tags });
    }
    // Core-owned snapshots are read locally; only names are sent to the editor.
    let cache = (|| -> Result<SubscriptionOverlayCache> {
        let mut data = Vec::new();
        std::fs::File::open({
            let runtime = astra_platform::storage::runtime_path_in(root, path, "subscriptions")?;
            if runtime.exists() {
                runtime
            } else {
                path.with_extension("subscription-cache.json")
            }
        })?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut data)?;
        ensure!(data.len() <= 16 * 1024 * 1024, "Cache exceeds size limit");
        let cache: SubscriptionOverlayCache = serde_json::from_slice(&data)?;
        ensure!(
            cache.version == SubscriptionOverlayCache::VERSION,
            "Unsupported subscription cache version"
        );
        Ok(cache)
    })();
    if let Ok(cache) = cache {
        for (name, view) in &mut result {
            if let Some(owned) = cache
                .subscriptions
                .get(name)
                .filter(|entry| entry.url == view.url)
            {
                let available: BTreeSet<&str> =
                    owned.outbounds.iter().map(|ob| ob.tag()).collect();
                view.tags = owned
                    .managed_nodes
                    .iter()
                    .filter(|tag| available.contains(tag.as_str()))
                    .cloned()
                    .collect();
            }
        }
    }
    for view in result.values_mut() {
        view.tags.sort();
        view.tags.dedup();
    }
    Ok(result)
}

#[cfg(test)]
#[path = "test/subscription_view_test.rs"]
mod tests;
