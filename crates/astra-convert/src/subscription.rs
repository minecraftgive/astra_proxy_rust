//! Bounded Clash subscription and proxy-provider loading, shared with Proxy Core.
use crate::{
    bundle_from_parts, convert_parts, convert_with_subscription, extract_nodes_from_yaml, get,
    required, s, seq, yes, Converted, ConvertedBundle, ConvertedNodes, ConvertedParts, Options,
};
use anyhow::{ensure, Context, Result};
use serde_yaml::Value as Y;
use std::{
    collections::{BTreeMap, HashSet},
    io::Read,
    path::Path,
};

const LIMIT: u64 = 8 * 1024 * 1024;
pub mod diagnostics;
pub mod http;
pub use astra_model::config::subscription::Subscription;
pub const LEGACY_SOURCE: &str = "__legacy__";
const SOURCE_CONFLICT: &str = "[subscription] conflicts with [subscriptions.__legacy__]";

pub fn validate_url(value: &str) -> Result<()> {
    astra_model::config::validate_remote_url(value)
        .map(|_| ())
        .context("subscription requires HTTP(S) without URL credentials")
}
pub use astra_model::config::validate_redirect;
#[cfg(feature = "download")]
pub fn download(url: &str, user_agent: &str) -> Result<String> {
    validate_url(url)?;
    let started = std::time::Instant::now();
    let agent = ureq::AgentBuilder::new().redirects(0).build();
    let mut url = url::Url::parse(url)?;
    for redirect in 0..=http::MAX_REDIRECTS {
        let endpoint = diagnostics::endpoint(url.as_str());
        tracing::info!(%endpoint, user_agent, redirect, timeout_secs = http::TIMEOUT.as_secs(),
            "subscription HTTP request started");
        let remaining = http::TIMEOUT
            .checked_sub(started.elapsed())
            .filter(|timeout| !timeout.is_zero())
            .context("subscription download timed out after 30s")?;
        let response = agent
            .get(url.as_str())
            .timeout(remaining)
            .set("User-Agent", user_agent)
            .set("Accept", "*/*")
            .set("Accept-Encoding", http::ACCEPT_ENCODING)
            .call()
            .or_else(|error| match error {
                ureq::Error::Status(_, response) => Ok(response),
                error => Err(anyhow::anyhow!(
                    "subscription transport: {}",
                    diagnostics::error(&anyhow::anyhow!(error.to_string()))
                )),
            })?;
        let status = response.status();
        let encoding = response
            .header("Content-Encoding")
            .unwrap_or("identity")
            .to_owned();
        let content_type = diagnostics::error(&anyhow::anyhow!(response
            .header("Content-Type")
            .unwrap_or("unknown")
            .to_owned()));
        tracing::info!(%endpoint, status, %content_type,
            content_encoding = %diagnostics::error(&anyhow::anyhow!(encoding.clone())),
            content_length = ?response.header("Content-Length").and_then(|s| s.parse::<u64>().ok()),
            elapsed_ms = started.elapsed().as_millis() as u64, "subscription HTTP response received");
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            ensure!(
                redirect < http::MAX_REDIRECTS,
                "too many subscription redirects (limit 10)"
            );
            let next = url.join(
                response
                    .header("Location")
                    .context("redirect location missing")?,
            )?;
            // Validate every hop before making a request, including URL credentials and TLS downgrade.
            validate_redirect(url.as_str(), next.as_str())?;
            tracing::info!(%endpoint, next_endpoint = %diagnostics::endpoint(next.as_str()), redirect = redirect + 1,
                "subscription HTTP redirect");
            url = next;
            continue;
        }
        ensure!((200..300).contains(&status), "subscription HTTP {status}");
        let text = http::decode(response.into_reader(), &encoding)?;
        tracing::info!(%endpoint, bytes = text.len(), redirects = redirect,
            elapsed_ms = started.elapsed().as_millis() as u64, "subscription download completed");
        return Ok(text);
    }
    unreachable!()
}
#[cfg(not(feature = "download"))]
pub fn download(_url: &str, _user_agent: &str) -> Result<String> {
    anyhow::bail!("network downloading is disabled; supply content or a download callback")
}
fn bounded(reader: impl Read) -> Result<String> {
    let mut data = Vec::new();
    reader
        .take(LIMIT + 1)
        .read_to_end(&mut data)
        .context("read subscription content")?;
    ensure!(data.len() as u64 <= LIMIT, "subscription exceeds 8 MiB");
    String::from_utf8(data).context("subscription must be UTF-8 YAML or share links")
}
fn matches(spec: &Y, node: &Y) -> Result<bool> {
    let name = required(node, "name")?;
    for (field, keep) in [("filter", true), ("exclude-filter", false)] {
        if let Some(pattern) = s(spec, field).filter(|p| !p.is_empty()) {
            let pattern = pattern.replace('`', "|");
            let regex = regex::RegexBuilder::new(&pattern)
                .size_limit(2 * 1024 * 1024)
                .build()
                .context("unsupported subscription filter expression")?;
            if regex.is_match(&name) != keep {
                return Ok(false);
            }
        }
    }
    if let Some(types) = s(spec, "exclude-type") {
        if types
            .split('|')
            .any(|kind| Some(kind) == get(node, "type").as_str())
        {
            return Ok(false);
        }
    }
    Ok(true)
}
/// Expand provider membership before the ordinary converter validates protocols/groups.
pub fn convert_clash(input: &str, options: &Options, user_agent: &str) -> Result<Converted> {
    convert_clash_with(input, options, user_agent, &download, None)
}

/// Convert a full Clash/Mihomo YAML (including providers) into a split 3-document Astra bundle.
pub fn convert_clash_bundle(
    input: &str,
    options: &Options,
    user_agent: &str,
) -> Result<ConvertedBundle> {
    let parts = convert_clash_parts_with(input, options, user_agent, &download, None)?;
    Ok(bundle_from_parts(parts)?.0)
}

/// Internal entry returning mutable parts plus counts so the CLI can bind `--subscribe` before splitting.
pub fn convert_clash_parts(
    input: &str,
    options: &Options,
    user_agent: &str,
) -> Result<(ConvertedBundle, usize, usize)> {
    let parts = convert_clash_parts_with(input, options, user_agent, &download, None)?;
    bundle_from_parts(parts)
}

fn expand_providers(
    input: &str,
    options: &Options,
    user_agent: &str,
    download: &dyn Fn(&str, &str) -> Result<String>,
    include_groups: bool,
) -> Result<(String, bool)> {
    let mut root: Y = serde_yaml::from_str(input).context("invalid Clash YAML")?;
    root.apply_merge()?;
    ensure!(root.is_mapping(), "Clash configuration must be a mapping");
    if get(&root, "proxy-providers").is_null() {
        return Ok((input.to_owned(), false));
    }
    for key in ["proxies", "proxy-groups"] {
        if !include_groups && key == "proxy-groups" {
            continue;
        }
        ensure!(
            get(&root, key).is_null() || get(&root, key).is_sequence(),
            "{key} must be an array"
        );
    }
    let providers = get(&root, "proxy-providers")
        .as_mapping()
        .context("proxy-providers must be a mapping")?
        .clone();
    ensure!(providers.len() <= 32, "too many proxy providers");
    let mut nodes = seq(&root, "proxies").to_vec();
    let mut names = std::collections::BTreeMap::new();
    for (name, spec) in providers {
        let name = name
            .as_str()
            .context("provider name must be a string")?
            .to_owned();
        let loaded;
        let provider = match required(&spec, "type")?.as_str() {
            "inline" => {
                loaded = get(&spec, "payload").clone();
                &loaded
            }
            "http" | "file" => {
                let text = if required(&spec, "type")? == "http" {
                    download(&required(&spec, "url")?, user_agent)
                        .with_context(|| format!("download HTTP proxy-provider {name}"))?
                } else {
                    ensure!(
                        !options.remote,
                        "remote subscriptions cannot reference local file providers"
                    );
                    bounded(std::fs::File::open(
                        options.base_dir.join(required(&spec, "path")?),
                    )?)?
                };
                let mut doc: Y =
                    serde_yaml::from_str(&text).context("invalid proxy-provider YAML")?;
                doc.apply_merge()?;
                loaded = get(&doc, "proxies").clone();
                &loaded
            }
            _ => anyhow::bail!("unsupported proxy-provider type"),
        };
        ensure!(
            get(&spec, "override").is_null(),
            "proxy-provider override is not supported; refusing to change node semantics"
        );
        let entries = provider
            .as_sequence()
            .context("proxy-provider requires a proxies/payload array")?;
        let entries = entries
            .iter()
            .filter_map(|v| match matches(&spec, v) {
                Ok(true) => Some(Ok(v.clone())),
                Ok(false) => None,
                Err(e) => Some(Err(e)),
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            nodes.len() + entries.len() <= 4096,
            "too many subscription nodes"
        );
        names.insert(
            name,
            entries
                .iter()
                .map(|v| required(v, "name"))
                .collect::<Result<Vec<_>>>()?,
        );
        nodes.extend(entries);
    }
    let updated_groups = if include_groups {
        let mut groups = seq(&root, "proxy-groups").to_vec();
        for group in &mut groups {
            let mut members = seq(group, "proxies").to_vec();
            let all_providers = yes(group, "include-all-providers") || yes(group, "include-all");
            let providers = if all_providers {
                names.keys().cloned().collect::<Vec<_>>()
            } else {
                seq(group, "use")
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .map(str::to_owned)
                            .context("provider reference must be a string")
                    })
                    .collect::<Result<Vec<_>>>()?
            };
            let mut added = vec![];
            if yes(group, "include-all-proxies") || yes(group, "include-all") {
                added.extend(
                    seq(&root, "proxies")
                        .iter()
                        .map(|v| required(v, "name"))
                        .collect::<Result<Vec<_>>>()?,
                );
            }
            for provider in providers {
                for member in names
                    .get(&provider)
                    .context("proxy group references unknown provider")?
                {
                    added.push(member.clone());
                }
            }
            added.sort();
            added.dedup();
            for member in added {
                let node = nodes
                    .iter()
                    .find(|v| get(v, "name").as_str() == Some(&member))
                    .context("missing provider node")?;
                if matches(group, node)? && !members.iter().any(|v| v.as_str() == Some(&member)) {
                    members.push(Y::String(member));
                }
            }
            let group_map = group
                .as_mapping_mut()
                .context("proxy group must be a mapping")?;
            // Provider-only candidates were filtered above; do not turn them into all nodes.
            group_map.insert(Y::String("include-all".into()), Y::Bool(false));
            group_map.insert(Y::String("include-all-proxies".into()), Y::Bool(false));
            group_map.insert(Y::String("proxies".into()), Y::Sequence(members));
        }
        Some(groups)
    } else {
        None
    };
    let mapping = root.as_mapping_mut().unwrap();
    if let Some(groups) = updated_groups {
        mapping.insert(Y::String("proxy-groups".into()), Y::Sequence(groups));
    }
    mapping.remove(Y::String("proxy-providers".into()));
    mapping.insert(Y::String("proxies".into()), Y::Sequence(nodes));
    Ok((serde_yaml::to_string(&root)?, true))
}

fn convert_clash_with(
    input: &str,
    options: &Options,
    user_agent: &str,
    download: &dyn Fn(&str, &str) -> Result<String>,
    previous: Option<&Subscription>,
) -> Result<Converted> {
    let (expanded_yaml, expanded) = expand_providers(input, options, user_agent, download, true)?;
    let mut result = convert_with_subscription(&expanded_yaml, options, previous)?;
    if expanded {
        result.warnings.insert(0, "已展开 proxy-providers".into());
    }
    Ok(result)
}

fn convert_clash_parts_with(
    input: &str,
    options: &Options,
    user_agent: &str,
    download: &dyn Fn(&str, &str) -> Result<String>,
    previous: Option<&Subscription>,
) -> Result<ConvertedParts> {
    let (expanded_yaml, expanded) = expand_providers(input, options, user_agent, download, true)?;
    let mut parts = convert_parts(&expanded_yaml, options, previous)?;
    if expanded {
        parts.warnings.insert(0, "已展开 proxy-providers".into());
    }
    Ok(parts)
}

/// Convert share links or Clash/Mihomo YAML (including providers) into clean `NodesConfig` TOML.
pub fn convert_nodes_only(
    input: &str,
    options: &Options,
    user_agent: &str,
) -> Result<ConvertedNodes> {
    if crate::share::is_share(input) {
        return crate::share::convert_links_nodes(input, options);
    }
    let mut root: Y = serde_yaml::from_str(input).context("invalid Clash YAML")?;
    root.apply_merge()?;
    let root = root
        .as_mapping()
        .context("Clash configuration must be a mapping")?;
    let mut nodes = serde_yaml::Mapping::new();
    for key in ["proxies", "proxy-providers"] {
        if let Some(value) = root.get(Y::String(key.into())) {
            nodes.insert(Y::String(key.into()), value.clone());
        }
    }
    let (expanded_yaml, expanded) = expand_providers(
        &serde_yaml::to_string(&nodes)?,
        options,
        user_agent,
        &download,
        false,
    )?;
    let mut result = extract_nodes_from_yaml(&expanded_yaml, false)?;
    if expanded {
        result.warnings.insert(0, "已展开 proxy-providers".into());
    }
    Ok(result)
}

/// Convert share links or Clash/Mihomo YAML (including providers and `proxy-groups`)
/// into `NodesConfig` TOML (`[proxy_groups]` + `[[outbounds]]`).
pub fn convert_node_group_file_with_ua(
    input: &str,
    options: &Options,
    user_agent: &str,
) -> Result<ConvertedNodes> {
    if crate::share::is_share(input) {
        return crate::share::convert_links_nodes(input, options);
    }
    let mut root: Y = serde_yaml::from_str(input).context("invalid Clash YAML")?;
    root.apply_merge()?;
    let root = root
        .as_mapping()
        .context("Clash configuration must be a mapping")?;
    let mut filtered = serde_yaml::Mapping::new();
    for key in ["proxies", "proxy-providers", "proxy-groups"] {
        if let Some(value) = root.get(Y::String(key.into())) {
            filtered.insert(Y::String(key.into()), value.clone());
        }
    }
    let (expanded_yaml, expanded) = expand_providers(
        &serde_yaml::to_string(&filtered)?,
        options,
        user_agent,
        &download,
        true,
    )?;
    let mut result = crate::extract_node_group_from_yaml(&expanded_yaml, options)?;
    if expanded {
        result.warnings.insert(0, "已展开 proxy-providers".into());
    }
    Ok(result)
}
/// Subscription imports deliberately ignore DNS, inbound and routing configuration.
pub fn convert_nodes(
    input: &str,
    options: &Options,
    user_agent: &str,
    import_groups: bool,
) -> Result<Converted> {
    convert_nodes_with(input, options, user_agent, import_groups, &download, None)
}
fn convert_nodes_with(
    input: &str,
    options: &Options,
    user_agent: &str,
    import_groups: bool,
    download: &dyn Fn(&str, &str) -> Result<String>,
    previous: Option<&Subscription>,
) -> Result<Converted> {
    if crate::share::is_share(input) {
        return crate::share::convert_links(input, options);
    }
    let mut root: Y = serde_yaml::from_str(input).context("invalid Clash YAML")?;
    root.apply_merge()?;
    let root = root
        .as_mapping()
        .context("Clash configuration must be a mapping")?;
    let mut nodes = serde_yaml::Mapping::new();
    for key in ["proxies", "proxy-providers", "proxy-groups"] {
        if key == "proxy-groups" && !import_groups {
            continue;
        }
        if let Some(value) = root.get(Y::String(key.into())) {
            nodes.insert(Y::String(key.into()), value.clone());
        }
    }
    convert_clash_with(
        &serde_yaml::to_string(&nodes)?,
        options,
        user_agent,
        download,
        previous,
    )
}
pub fn fetch(config: &Subscription, base_dir: &Path) -> Result<Converted> {
    fetch_with(config, base_dir, &download)
}
/// Let the embedding core supply its protected network path, including providers.
pub fn fetch_with(
    config: &Subscription,
    base_dir: &Path,
    download: &dyn Fn(&str, &str) -> Result<String>,
) -> Result<Converted> {
    config.validate()?;
    let text = download(&config.url, &config.user_agent).context("download subscription")?;
    ensure!(!text.trim_start_matches('\u{feff}').trim_start().starts_with('<'),
        "subscription returned HTML/XML instead of Clash YAML or share links; check URL and authorization");
    let converted = convert_nodes_with(
        &text,
        &Options {
            base_dir: base_dir.into(),
            remote: true,
            ..Default::default()
        },
        &config.user_agent,
        config.import_groups,
        download,
        Some(config),
    )
    .context("parse/convert subscription nodes")?;
    ensure!(
        converted.nodes > 0,
        "subscription contains no supported nodes: {}",
        diagnostics::error(&anyhow::anyhow!(converted
            .warnings
            .iter()
            .take(8)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ")))
    );
    Ok(converted)
}
/// Merge subscription-owned nodes and groups by tag, preserving local runtime settings.
pub fn merge(current: &str, converted: &str, ownership: &mut Subscription) -> Result<String> {
    let mut document: toml::Table = toml::from_str(current)?;
    let remote: toml::Table = toml::from_str(converted)?;
    let mut managed = ownership.clone();
    merge_document(&mut document, &remote, &mut managed)?;
    let text = toml::to_string_pretty(&document)?;
    *ownership = managed;
    Ok(text)
}

fn tag(node: &toml::Value) -> Option<&str> {
    node.get("tag")?.as_str()
}

fn merge_document(
    current: &mut toml::Table,
    remote: &toml::Table,
    ownership: &mut Subscription,
) -> Result<()> {
    let incoming = remote
        .get("outbounds")
        .and_then(|v| v.as_array())
        .context("subscription has no nodes")?;
    ensure!(
        !incoming.is_empty(),
        "subscription contains no supported nodes"
    );
    let local = current
        .entry("outbounds")
        .or_insert_with(|| toml::Value::Array(vec![]))
        .as_array_mut()
        .context("invalid outbounds")?;
    let owned: HashSet<_> = ownership.managed_nodes.iter().map(String::as_str).collect();
    let mut tags: HashSet<_> = local
        .iter()
        .filter_map(tag)
        .filter(|name| !owned.contains(name))
        .map(str::to_owned)
        .collect();
    let mut incoming_by_tag = BTreeMap::new();
    let mut managed_nodes: Vec<String> = Vec::with_capacity(incoming.len());
    for node in incoming {
        let tag = tag(node).context("node has no tag")?;
        ensure!(
            tags.insert(tag.into()),
            "subscription conflicts with a local node"
        );
        managed_nodes.push(tag.into());
        incoming_by_tag.insert(tag, node);
    }
    local.retain_mut(|node| {
        let Some(name) = tag(node).filter(|name| owned.contains(name)) else {
            return true;
        };
        let Some(next) = incoming_by_tag.remove(name) else {
            return false;
        };
        if node != next {
            *node = next.clone();
        }
        true
    });
    for name in &managed_nodes {
        if let Some(node) = incoming_by_tag.remove(name.as_str()) {
            local.push(node.clone());
        }
    }
    let groups = current
        .entry("proxy_groups")
        .or_insert_with(|| toml::Value::Table(Default::default()))
        .as_table_mut()
        .context("invalid groups")?;
    let mut managed_groups = vec![];
    if ownership.import_groups {
        let incoming = remote.get("proxy_groups").and_then(toml::Value::as_table);
        let owned: HashSet<_> = ownership
            .managed_groups
            .iter()
            .map(String::as_str)
            .collect();
        groups.retain(|name, _| {
            !owned.contains(name) || incoming.is_some_and(|groups| groups.contains_key(name))
        });
        for (name, group) in incoming.into_iter().flatten() {
            // Explicit local groups take precedence over subscription groups.
            if groups.contains_key(name) && !owned.contains(name.as_str()) {
                continue;
            }
            let mut group = group
                .as_table()
                .context("invalid subscription group")?
                .clone();
            if let Some(previous) = groups.get(name).and_then(|v| v.as_table()) {
                for (key, value) in previous {
                    if key.starts_with("disconnect_on_") {
                        group.insert(key.clone(), value.clone());
                    }
                }
            }
            // Preserve a manual selection while it remains a valid candidate.
            if let Some(selected) = groups
                .get(name)
                .and_then(|v| v.get("selected"))
                .and_then(|v| v.as_str())
            {
                if group.get("mode").and_then(|v| v.as_str()) != Some("relay")
                    && (group
                        .get("members")
                        .and_then(|v| v.as_array())
                        .is_some_and(|m| m.iter().any(|m| m.as_str() == Some(selected)))
                        || (group.get("include_all").and_then(|v| v.as_bool()) == Some(true)
                            && tags.contains(selected)))
                {
                    group.insert("selected".into(), selected.into());
                }
            }
            if groups.get(name).and_then(toml::Value::as_table) != Some(&group) {
                groups.insert(name.clone(), toml::Value::Table(group));
            }
            managed_groups.push(name.clone());
        }
    }
    ownership.managed_nodes = managed_nodes;
    ownership.managed_groups = managed_groups;
    Ok(())
}

/// Materialize a stable group per subscription. Local group settings are retained.
pub fn prepare_groups(document: &mut toml::Table) -> Result<()> {
    prepare_groups_named_by(document, |source| source)
}

fn prepare_groups_named_by(
    document: &mut toml::Table,
    default_name: fn(&str) -> &str,
) -> Result<()> {
    let sources = document
        .get("subscriptions")
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default();
    let nodes: HashSet<String> = document
        .get("outbounds")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.get("tag")?.as_str().map(str::to_owned))
        .collect();
    let groups = document
        .entry("proxy_groups")
        .or_insert_with(|| toml::Value::Table(Default::default()))
        .as_table_mut()
        .context("invalid groups")?;
    for (source, settings) in sources {
        let existing = groups
            .iter()
            .find(|(_, g)| g.get("subscription").and_then(|v| v.as_str()) == Some(source.as_str()))
            .map(|(n, _)| n.clone());
        let name = if let Some(name) = existing {
            name
        } else {
            let stem: String = default_name(&source)
                .chars()
                .scan(0usize, |len, c| {
                    *len += c.len_utf8();
                    (*len <= 42).then_some(c)
                })
                .collect();
            let mut name = stem.clone();
            let mut index = 1;
            while name == "PROXY"
                || astra_model::groups::builtin(&name)
                || nodes.contains(&name)
                || groups.contains_key(&name)
            {
                name = format!("{stem}-subscription-{index}");
                index += 1;
            }
            name
        };
        let group = groups
            .entry(name)
            .or_insert_with(|| toml::Value::Table(Default::default()))
            .as_table_mut()
            .context("invalid subscription group")?;
        group.insert("subscription".into(), source.into());
        group.entry("mode").or_insert_with(|| "select".into());
        group
            .entry("include_in_proxy")
            .or_insert_with(|| true.into());
        let members: Vec<_> = settings
            .get("managed_nodes")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter(|v| v.as_str().is_some_and(|s| nodes.contains(s)))
            .cloned()
            .collect();
        if group.get("selected").is_some_and(|s| !members.contains(s)) {
            group.remove("selected");
        }
        group.insert("members".into(), members.into());
    }
    Ok(())
}

/// Migrate only the legacy source and materialize its old group identity, preserving local edits.
pub fn migrate_legacy_source(doc: &mut toml_edit::DocumentMut) -> Result<()> {
    use toml_edit::{DocumentMut, Item, Table};
    if !doc.contains_key("subscription") {
        return Ok(());
    }
    let mut data: toml::Table = toml::from_str(&doc.to_string())?;
    let legacy = data.remove("subscription").unwrap();
    ensure!(legacy.is_table(), "subscription must be a table");
    let sources = data
        .entry("subscriptions")
        .or_insert_with(|| toml::Value::Table(Default::default()))
        .as_table_mut()
        .context("subscriptions must be a table")?;
    ensure!(!sources.contains_key(LEGACY_SOURCE), SOURCE_CONFLICT);
    sources.insert(LEGACY_SOURCE.into(), legacy);
    prepare_groups_named_by(&mut data, |source| {
        if source == LEGACY_SOURCE {
            "subscription"
        } else {
            source
        }
    })?;
    let (group_name, group) = data["proxy_groups"]
        .as_table()
        .unwrap()
        .iter()
        .find(|(_, g)| g.get("subscription").and_then(|v| v.as_str()) == Some(LEGACY_SOURCE))
        .context("legacy subscription has no proxy group")?;
    let legacy = doc.remove("subscription").unwrap();
    let sources = doc
        .entry("subscriptions")
        .or_insert(Item::Table(Table::new()));
    // Keep a block source as a block so inline-table formatting cannot strip its comments.
    if legacy.is_table() {
        if let Some(inline) = sources.as_inline_table_mut() {
            let decor = inline.decor().clone();
            let mut table = std::mem::take(inline).into_table();
            *table.decor_mut() = decor;
            *sources = Item::Table(table);
        }
    }
    sources
        .as_table_like_mut()
        .context("subscriptions must be a table")?
        .insert(LEGACY_SOURCE, legacy);
    let groups = doc
        .entry("proxy_groups")
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .context("proxy_groups must be a table")?;
    if !groups.contains_key(group_name) {
        let group: DocumentMut = toml::to_string(group)?.parse()?;
        groups.insert(group_name, Item::Table(group.into_table()));
    }
    Ok(())
}

/// Named subscription refresh updates only that source and its generated group.
pub fn merge_named(
    current: &str,
    converted: &str,
    ownership: &mut Subscription,
    source: &str,
) -> Result<String> {
    let previous: toml::Table = toml::from_str(current)?;
    let mut document = previous.clone();
    let remote = toml::from_str(converted)?;
    let mut managed = ownership.clone();
    merge_document(&mut document, &remote, &mut managed)?;
    record_ownership(&mut document, source, &managed)?;
    finalize_groups(&mut document)?;
    let text = if document == previous {
        current.to_owned()
    } else {
        toml::to_string_pretty(&document)?
    };
    *ownership = managed;
    Ok(text)
}

/// Carry subscription-owned data forward when the saved local configuration changes.
pub fn restore(current: &str, cached: &str) -> Result<String> {
    let mut document: toml::Table = toml::from_str(current)?;
    let cached: toml::Table = toml::from_str(cached)?;
    let sources = |doc: &toml::Table| -> Result<BTreeMap<String, Subscription>> {
        doc.get("subscriptions")
            .map(|value| value.clone().try_into().map_err(Into::into))
            .unwrap_or_else(|| Ok(BTreeMap::new()))
    };
    let previous = sources(&cached)?;
    let current_sources = sources(&document)?;
    let cached_nodes: BTreeMap<_, _> = cached
        .get("outbounds")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|node| Some((tag(node)?, node)))
        .collect();
    let cached_groups = cached.get("proxy_groups").and_then(toml::Value::as_table);
    for (name, mut managed) in current_sources {
        let Some(old) = previous.get(&name) else {
            continue;
        };
        let local_nodes: HashSet<_> = document
            .get("outbounds")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(tag)
            .collect();
        let local_groups = document.get("proxy_groups").and_then(toml::Value::as_table);
        let nodes: Vec<_> = old
            .managed_nodes
            .iter()
            .filter(|tag| {
                (!local_nodes.contains(tag.as_str()) || managed.managed_nodes.contains(tag))
                    && !local_groups.is_some_and(|groups| groups.contains_key(tag.as_str()))
            })
            .filter_map(|name| cached_nodes.get(name.as_str()).map(|node| (*node).clone()))
            .collect();
        if nodes.is_empty() {
            continue;
        }
        let groups: toml::Table = old
            .managed_groups
            .iter()
            .filter(|name| !local_nodes.contains(name.as_str()))
            .filter_map(|name| Some((name.clone(), cached_groups?.get(name)?.clone())))
            .collect();
        let remote = [
            ("outbounds".into(), toml::Value::Array(nodes)),
            ("proxy_groups".into(), toml::Value::Table(groups)),
        ]
        .into_iter()
        .collect();
        merge_document(&mut document, &remote, &mut managed)?;
        record_ownership(&mut document, &name, &managed)?;
    }
    if document.get("subscriptions").is_some() {
        finalize_groups(&mut document)?;
    }
    Ok(toml::to_string_pretty(&document)?)
}

fn record_ownership(
    document: &mut toml::Table,
    source: &str,
    ownership: &Subscription,
) -> Result<()> {
    let settings = document
        .get_mut("subscriptions")
        .and_then(|v| v.as_table_mut())
        .and_then(|s| s.get_mut(source))
        .context("subscription source missing")?
        .as_table_mut()
        .context("invalid subscription")?;
    settings.insert(
        "managed_nodes".into(),
        ownership
            .managed_nodes
            .iter()
            .cloned()
            .map(toml::Value::String)
            .collect::<Vec<_>>()
            .into(),
    );
    settings.insert(
        "managed_groups".into(),
        ownership
            .managed_groups
            .iter()
            .cloned()
            .map(toml::Value::String)
            .collect::<Vec<_>>()
            .into(),
    );
    Ok(())
}

fn finalize_groups(document: &mut toml::Table) -> Result<()> {
    prepare_groups(document)?;
    let groups: BTreeMap<String, astra_model::groups::Group> =
        document["proxy_groups"].clone().try_into()?;
    let nodes = document
        .get("outbounds")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.get("tag")?.as_str().map(str::to_owned))
        .collect();
    let expanded = astra_model::groups::expand(&groups, &nodes).map_err(anyhow::Error::msg)?;
    for (name, group) in &expanded {
        if group.selected.as_ref().is_some_and(|tag| {
            astra_model::groups::member_path(&expanded, name, tag).is_none()
                && !astra_model::groups::pending_subscription_selection(&expanded, name)
        }) {
            document["proxy_groups"][name]
                .as_table_mut()
                .unwrap()
                .remove("selected");
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigratedSubscriptionNodeFile {
    pub name: String,
    pub file_name: String,
    pub nodes_toml: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscriptionMigrationResult {
    pub core_toml: String,
    pub node_files: Vec<MigratedSubscriptionNodeFile>,
}

fn sanitize_file_component(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_control()
            || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            || ch.is_whitespace()
        {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim_matches(['.', '-']);
    let base = if trimmed.is_empty() { fallback } else { trimmed };
    let truncated = crate::truncate_utf8(base, 64).trim_matches(['.', '-']);
    if truncated.is_empty() {
        fallback.to_owned()
    } else {
        truncated.to_owned()
    }
}

pub fn subscription_node_file_name(
    core_stem: &str,
    sub_name: &str,
    reserved_file_names: &HashSet<String>,
) -> String {
    let stem = if core_stem.trim().is_empty() {
        "core"
    } else {
        core_stem.trim()
    };
    let sub = sanitize_file_component(sub_name, "subscription");
    let companion = format!("{stem}.nodes.toml");
    let is_reserved = |candidate: &str| {
        candidate.eq_ignore_ascii_case(&companion)
            || reserved_file_names
                .iter()
                .any(|item| item.eq_ignore_ascii_case(candidate))
    };
    let initial = format!("{stem}.{sub}.nodes.toml");
    if !is_reserved(&initial) {
        return initial;
    }
    let mut index = 2usize;
    loop {
        let candidate = format!("{stem}.{sub}-{index}.nodes.toml");
        if !is_reserved(&candidate) {
            return candidate;
        }
        index += 1;
    }
}

fn serialize_migrated_nodes_config(
    nodes_cfg: &astra_model::config::nodes::NodesConfig,
) -> Result<String> {
    let mut table = toml::Table::new();
    if let Some(sub) = &nodes_cfg.subscription {
        table.insert("subscription".into(), toml::Value::try_from(sub)?);
    }
    if !nodes_cfg.proxy_groups.is_empty() {
        table.insert(
            "proxy_groups".into(),
            toml::Value::Table(crate::format_proxy_groups_table(
                nodes_cfg.proxy_groups.clone(),
            )?),
        );
    }
    if !nodes_cfg.outbounds.is_empty() {
        table.insert(
            "outbounds".into(),
            toml::Value::try_from(&nodes_cfg.outbounds)?,
        );
    }
    let text = toml::to_string_pretty(&table)?;
    astra_model::config::nodes::validate_nodes_text(&text).map_err(anyhow::Error::msg)?;
    Ok(text)
}

fn remove_migrated_outbounds_from_doc(
    doc: &mut toml_edit::DocumentMut,
    moved_tags: &HashSet<String>,
) {
    if moved_tags.is_empty() {
        return;
    }
    let Some(item) = doc.get_mut("outbounds") else {
        return;
    };
    let empty = match item {
        toml_edit::Item::ArrayOfTables(aot) => {
            let kept: Vec<_> = aot
                .iter()
                .filter(|t| {
                    t.get("tag")
                        .and_then(|v| v.as_str())
                        .is_none_or(|tag| !moved_tags.contains(tag))
                })
                .cloned()
                .collect();
            aot.clear();
            for table in kept {
                aot.push(table);
            }
            aot.is_empty()
        }
        toml_edit::Item::Value(toml_edit::Value::Array(arr)) => {
            arr.retain(|v| {
                v.as_inline_table()
                    .and_then(|t| t.get("tag"))
                    .and_then(|v| v.as_str())
                    .is_none_or(|tag| !moved_tags.contains(tag))
            });
            arr.is_empty()
        }
        _ => false,
    };
    if empty {
        doc.remove("outbounds");
    }
}

fn append_node_files_preserving_format(
    doc: &mut toml_edit::DocumentMut,
    new_files: &[String],
) -> Result<()> {
    if new_files.is_empty() {
        return Ok(());
    }
    if let Some(item) = doc.get_mut("node_files") {
        let arr = item
            .as_array_mut()
            .context("node_files in core config must be an array")?;
        for file_name in new_files {
            if !arr
                .iter()
                .any(|v| v.as_str().is_some_and(|s| s == file_name))
            {
                arr.push(file_name.as_str());
            }
        }
        return Ok(());
    }

    let mut arr = toml_edit::Array::new();
    for file_name in new_files {
        arr.push(file_name.as_str());
    }
    // Insert at root before any [table] / [[array_of_tables]] entries so TOML remains valid.
    let first_table_idx = doc
        .as_table()
        .iter()
        .position(|(_, v)| {
            matches!(
                v,
                toml_edit::Item::Table(_) | toml_edit::Item::ArrayOfTables(_)
            )
        });
    doc.insert("node_files", toml_edit::Item::Value(toml_edit::Value::Array(arr)));
    if let Some(table_idx) = first_table_idx {
        let mut ordered = toml_edit::Table::new();
        let keys: Vec<String> = doc
            .as_table()
            .iter()
            .map(|(k, _)| k.to_owned())
            .collect();
        let mut root_items = Vec::new();
        for key in keys {
            if let Some((k, v)) = doc.as_table_mut().remove_entry(&key) {
                root_items.push((k, v));
            }
        }
        let mut node_files_entry = Some(root_items.pop().expect("just inserted node_files"));
        for (idx, (k, v)) in root_items.into_iter().enumerate() {
            if idx == table_idx {
                if let Some((nk, nv)) = node_files_entry.take() {
                    ordered.insert_formatted(&nk, nv);
                }
            }
            ordered.insert_formatted(&k, v);
        }
        if let Some((nk, nv)) = node_files_entry.take() {
            ordered.insert_formatted(&nk, nv);
        }
        *doc.as_table_mut() = ordered;
    }
    Ok(())
}

pub fn migrate_subscriptions_to_node_files(
    core_stem: &str,
    core_toml: &str,
    reserved_file_names: &HashSet<String>,
    overlay: Option<&astra_model::config::subscription::SubscriptionOverlayCache>,
) -> Result<Option<SubscriptionMigrationResult>> {
    let mut doc: toml_edit::DocumentMut = core_toml.parse().context("parse core TOML")?;
    let has_legacy = doc.contains_key("subscription");
    let has_subs = doc
        .get("subscriptions")
        .and_then(|item| item.as_table_like())
        .is_some_and(|table| !table.is_empty());
    if !has_legacy && !has_subs {
        return Ok(None);
    }
    if has_legacy {
        migrate_legacy_source(&mut doc)?;
    }

    let parsed_core: astra_model::config::proxy::ProxyConfig =
        toml::from_str(&doc.to_string()).context("parse core configuration")?;
    if parsed_core.subscriptions.is_empty() {
        return Ok(None);
    }

    let mut taken_files = reserved_file_names.clone();
    for existing in &parsed_core.node_files {
        taken_files.insert(existing.clone());
    }

    let mut node_files = Vec::with_capacity(parsed_core.subscriptions.len());
    let mut new_file_names = Vec::with_capacity(parsed_core.subscriptions.len());
    let mut moved_group_names = Vec::new();
    let mut moved_outbound_tags = HashSet::new();

    for (sub_name, mut sub_cfg) in parsed_core.subscriptions.clone() {
        sub_cfg
            .validate()
            .with_context(|| format!("validate subscription {sub_name}"))?;
        let file_name = subscription_node_file_name(core_stem, &sub_name, &taken_files);
        taken_files.insert(file_name.clone());

        let mut nodes_cfg = astra_model::config::nodes::NodesConfig::default();
        if let Some(entry) = overlay.and_then(|cache| cache.subscriptions.get(&sub_name)) {
            nodes_cfg.outbounds = entry.outbounds.clone();
            if !entry.managed_nodes.is_empty() {
                sub_cfg.managed_nodes = entry.managed_nodes.clone();
            } else if !entry.outbounds.is_empty() {
                sub_cfg.managed_nodes = entry
                    .outbounds
                    .iter()
                    .map(|ob| ob.tag().to_owned())
                    .collect();
            }
            if !entry.managed_groups.is_empty() {
                sub_cfg.managed_groups = entry.managed_groups.clone();
            }
            for (gname, mut group) in entry.groups.clone() {
                group.subscription = None;
                nodes_cfg.proxy_groups.insert(gname, group);
            }
        }

        if nodes_cfg.outbounds.is_empty()
            && !sub_cfg.managed_nodes.is_empty()
            && !parsed_core.outbounds.is_empty()
        {
            let owned: HashSet<&str> = sub_cfg.managed_nodes.iter().map(String::as_str).collect();
            for ob in &parsed_core.outbounds {
                if owned.contains(ob.tag()) {
                    moved_outbound_tags.insert(ob.tag().to_owned());
                    nodes_cfg.outbounds.push(ob.clone());
                }
            }
        }

        for (gname, group) in &parsed_core.proxy_groups {
            if group.subscription.as_deref() != Some(sub_name.as_str()) {
                continue;
            }
            moved_group_names.push(gname.clone());
            let mut moved = group.clone();
            moved.subscription = None;
            if moved.members.is_empty() {
                if let Some(cached) = nodes_cfg
                    .proxy_groups
                    .get(gname)
                    .filter(|g| !g.members.is_empty())
                {
                    moved.members = cached.members.clone();
                } else if !nodes_cfg.outbounds.is_empty() {
                    let cached_tags: Vec<String> = nodes_cfg
                        .outbounds
                        .iter()
                        .map(|ob| ob.tag().to_owned())
                        .collect();
                    moved.members = cached_tags;
                } else if moved.mode != astra_model::groups::Mode::Relay {
                    moved.include_all = true;
                }
            }
            nodes_cfg.proxy_groups.insert(gname.clone(), moved);
        }

        nodes_cfg.subscription = Some(sub_cfg);
        let nodes_toml = serialize_migrated_nodes_config(&nodes_cfg)?;
        new_file_names.push(file_name.clone());
        node_files.push(MigratedSubscriptionNodeFile {
            name: sub_name,
            file_name,
            nodes_toml,
        });
    }

    doc.remove("subscriptions");
    doc.remove("subscription");
    if let Some(groups_item) = doc.get_mut("proxy_groups") {
        if let Some(groups_table) = groups_item.as_table_like_mut() {
            for gname in &moved_group_names {
                groups_table.remove(gname);
            }
            if groups_table.is_empty() {
                doc.remove("proxy_groups");
            }
        }
    }
    remove_migrated_outbounds_from_doc(&mut doc, &moved_outbound_tags);
    append_node_files_preserving_format(&mut doc, &new_file_names)?;

    let core_out = doc.to_string();
    ensure!(
        core_out.len() <= astra_model::config::DOCUMENT_LIMIT,
        "migrated core configuration exceeds 1 MiB"
    );
    let _: astra_model::config::proxy::ProxyConfig =
        toml::from_str(&core_out).context("migrated core configuration is invalid")?;

    Ok(Some(SubscriptionMigrationResult {
        core_toml: core_out,
        node_files,
    }))
}
