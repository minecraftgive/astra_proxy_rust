use crate::management::v2::SubscriptionNodes;
use anyhow::{ensure, Result};
use astra_model::config::{
    nodes::nodes_path_for, subscription::SubscriptionOverlayCache, NODES_DOCUMENT_LIMIT,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    io::Read,
    path::{Path, PathBuf},
};

pub fn read(path: &Path) -> Result<BTreeMap<String, SubscriptionNodes>> {
    read_in(&astra_platform::storage::runtime_root()?, path)
}

fn normalize_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    })
}

fn read_bounded_optional(path: &Path) -> Result<Option<String>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Ok(None);
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(NODES_DOCUMENT_LIMIT as u64 + 1)
        .read_to_string(&mut text)?;
    ensure!(
        text.len() <= NODES_DOCUMENT_LIMIT,
        "Node configuration exceeds {} MiB",
        NODES_DOCUMENT_LIMIT / (1024 * 1024)
    );
    Ok(Some(text))
}

fn node_source_subscription_name(core_path: &Path, node_path: &Path, is_companion: bool) -> String {
    if is_companion {
        return "subscription".to_owned();
    }
    let core_stem = core_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("core");
    let file_name = node_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("subscription");
    let stripped = file_name
        .strip_suffix(".nodes.toml")
        .or_else(|| file_name.strip_suffix(".toml"))
        .unwrap_or(file_name);
    let prefix = format!("{core_stem}.");
    let candidate = stripped
        .strip_prefix(&prefix)
        .filter(|rest| !rest.is_empty())
        .unwrap_or(stripped);
    if candidate.is_empty() {
        "subscription".to_owned()
    } else {
        candidate.to_owned()
    }
}

fn unique_subscription_key(result: &BTreeMap<String, SubscriptionNodes>, base: String) -> String {
    if !result.contains_key(&base) {
        return base;
    }
    let mut index = 2usize;
    loop {
        let candidate = format!("{base}-{index}");
        if !result.contains_key(&candidate) {
            return candidate;
        }
        index += 1;
    }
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
    if let Ok(cache) = &cache {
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

    let core_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let companion_path = nodes_path_for(path);
    let companion_norm = normalize_path(&companion_path);
    let mut node_candidates: Vec<(PathBuf, bool)> = Vec::new();
    let mut seen_paths = HashSet::new();
    if let Some(entries) = doc.get("node_files").and_then(toml::Value::as_array) {
        for entry in entries {
            let Some(raw) = entry.as_str() else {
                continue;
            };
            let resolved = astra_model::config::resolve(core_dir, raw);
            let norm = normalize_path(&resolved);
            if norm == companion_norm || !seen_paths.insert(norm) {
                continue;
            }
            node_candidates.push((resolved, false));
        }
    }
    if seen_paths.insert(companion_norm) {
        node_candidates.push((companion_path, true));
    }

    for (node_path, is_companion) in node_candidates {
        let Some(text) = read_bounded_optional(&node_path)? else {
            continue;
        };
        let node_doc: toml::Table = toml::from_str(&text)?;
        let Some(sub) = node_doc.get("subscription").and_then(toml::Value::as_table) else {
            continue;
        };
        let url = sub
            .get("url")
            .and_then(toml::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let managed_nodes: Vec<String> = sub
            .get("managed_nodes")
            .and_then(toml::Value::as_array)
            .map(|v| {
                v.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let available: BTreeSet<String> = node_doc
            .get("outbounds")
            .and_then(toml::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("tag").and_then(toml::Value::as_str))
                    .filter(|tag| !tag.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        let base_name = node_source_subscription_name(path, &node_path, is_companion);
        let mut tags: Vec<String> = if !available.is_empty() {
            managed_nodes
                .iter()
                .filter(|tag| available.contains(tag.as_str()))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        if tags.is_empty() {
            if let Ok(cache) = &cache {
                if let Some(owned) = cache
                    .subscriptions
                    .get(&base_name)
                    .filter(|entry| entry.url == url)
                {
                    let cached_available: BTreeSet<&str> =
                        owned.outbounds.iter().map(|ob| ob.tag()).collect();
                    tags = owned
                        .managed_nodes
                        .iter()
                        .filter(|tag| cached_available.contains(tag.as_str()))
                        .cloned()
                        .collect();
                }
            }
        }
        if tags.is_empty() && available.is_empty() {
            tags = managed_nodes;
        }
        let key = unique_subscription_key(&result, base_name);
        result.insert(key, SubscriptionNodes { url, tags });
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
