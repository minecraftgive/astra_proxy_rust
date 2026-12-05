use super::*;
use astra_ipc::management::v2::{ErrorCode, FileScope, NodeSourceInfo, NodeSourceKind};
use astra_model::{
    config::{
        nodes::{nodes_path_for, nodes_template, validate_nodes_text, NodesConfig},
        protocol::OutboundConfig,
        proxy::ProxyConfig,
        subscription::SubscriptionOverlayCache,
        NODES_DOCUMENT_LIMIT,
    },
    control::ConfigFileSnapshot,
    groups::{builtin, reserved, Group, Mode},
};
use sha2::Digest;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::OsString,
    path::{Component, Path, PathBuf},
};

pub(crate) fn read_nodes_text(path: &Path) -> Result<String> {
    let meta = fs::symlink_metadata(path)?;
    anyhow::ensure!(
        !meta.file_type().is_symlink() && meta.file_type().is_file(),
        crate::error::message(
            ErrorCode::InvalidRequest,
            format!("Node file {} must be a regular file", path.display())
        )
    );
    let mut text = String::new();
    fs::File::open(path)?
        .take(NODES_DOCUMENT_LIMIT as u64 + 1)
        .read_to_string(&mut text)?;
    anyhow::ensure!(
        text.len() <= NODES_DOCUMENT_LIMIT,
        crate::error::message(
            ErrorCode::InvalidRequest,
            "Nodes configuration exceeds 2 MiB"
        )
    );
    Ok(text)
}

pub(crate) fn read_nodes_if_exists(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(_) => read_nodes_text(path).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Only `NotFound` creates the starter `.nodes.toml` template; existing files and errors are preserved.
pub(crate) fn ensure_nodes_config(core_path: &Path) -> Result<PathBuf> {
    let nodes_path = nodes_path_for(core_path);
    match fs::symlink_metadata(&nodes_path) {
        Ok(_) => return Ok(nodes_path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Inspect nodes configuration {}", nodes_path.display()))
        }
    }
    let parent = nodes_path
        .parent()
        .context("Nodes configuration needs a parent directory")?;
    let parent_existed = parent.exists();
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .with_context(|| format!("Create configuration directory {}", parent.display()))?;
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&nodes_path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(nodes_path),
        Err(error) => {
            return Err(error).with_context(|| {
                format!("Create default nodes configuration {}", nodes_path.display())
            })
        }
    };
    if !parent_existed {
        set_private(parent, 0o700)?;
    }
    set_private(&nodes_path, 0o600)?;
    let template = nodes_template();
    if let Err(error) = file
        .write_all(template.as_bytes())
        .and_then(|()| file.sync_all())
    {
        let _ = fs::remove_file(&nodes_path);
        return Err(error).context("Write default nodes configuration");
    }
    Ok(nodes_path)
}

pub(crate) fn node_files_entries(effective_core_text: &str) -> Vec<String> {
    if let Ok(config) = toml::from_str::<ProxyConfig>(effective_core_text) {
        return config.node_files;
    }
    toml::from_str::<toml::Value>(effective_core_text)
        .ok()
        .and_then(|val| val.get("node_files").and_then(toml::Value::as_array).cloned())
        .map(|items| {
            items
                .into_iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn core_has_external_nodes(core_path: &Path, effective_core_text: &str) -> bool {
    let Ok(core_dir) = core_path.parent().context("missing core parent") else {
        return false;
    };
    let companion = nodes_path_for(core_path);
    if let Ok(Some(text)) = read_nodes_if_exists(&companion) {
        if count_outbounds_lenient(&text) > 0 || subscription_url_lenient(&text).is_some() {
            return true;
        }
    }
    for entry in node_files_entries(effective_core_text) {
        let resolved = astra_model::config::resolve(core_dir, &entry);
        if let Ok(Some(text)) = read_nodes_if_exists(&resolved) {
            if count_outbounds_lenient(&text) > 0 || subscription_url_lenient(&text).is_some() {
                return true;
            }
        }
    }
    false
}

pub(crate) fn collect_node_snapshots_strict(
    core_path: &Path,
    core_text: &str,
) -> Result<Vec<ConfigFileSnapshot>> {
    let canonical_core = fs::canonicalize(core_path)?;
    let core_dir = canonical_core
        .parent()
        .context("Configuration needs a parent directory")?;
    let effective = astra_platform::config_migration::core_for_host(core_text)?.0;
    let config: ProxyConfig = toml::from_str(&effective)?;
    let mut snapshots = Vec::new();
    for entry in &config.node_files {
        let resolved = astra_model::config::resolve(core_dir, entry);
        let canonical = fs::canonicalize(&resolved)
            .with_context(|| format!("Read node file {}", resolved.display()))?;
        let text = read_nodes_text(&canonical)?;
        snapshots.push(ConfigFileSnapshot {
            path: canonical,
            text,
        });
    }
    let companion = nodes_path_for(&canonical_core);
    if let Some(text) = read_nodes_if_exists(&companion)? {
        let canonical = fs::canonicalize(&companion)?;
        snapshots.push(ConfigFileSnapshot {
            path: canonical,
            text,
        });
    }
    Ok(snapshots)
}

pub(crate) fn collect_node_snapshots_best_effort(
    core_path: &Path,
    core_text: &str,
) -> Vec<ConfigFileSnapshot> {
    let canonical_core = fs::canonicalize(core_path).unwrap_or_else(|_| core_path.to_path_buf());
    let Some(core_dir) = canonical_core.parent() else {
        return Vec::new();
    };
    let effective = astra_platform::config_migration::core_for_host(core_text)
        .map(|(cow, _)| cow.into_owned())
        .unwrap_or_else(|_| core_text.to_owned());
    let mut snapshots = Vec::new();
    for entry in node_files_entries(&effective) {
        let resolved = astra_model::config::resolve(core_dir, &entry);
        if let Ok(canonical) = fs::canonicalize(&resolved) {
            if let Ok(text) = read_nodes_text(&canonical) {
                snapshots.push(ConfigFileSnapshot {
                    path: canonical,
                    text,
                });
            }
        }
    }
    let companion = nodes_path_for(&canonical_core);
    if let Ok(Some(text)) = read_nodes_if_exists(&companion) {
        let canonical = fs::canonicalize(&companion).unwrap_or(companion);
        snapshots.push(ConfigFileSnapshot {
            path: canonical,
            text,
        });
    }
    snapshots
}

fn node_source_stem(core_path: Option<&Path>, node_path: &Path, is_companion: bool) -> String {
    if is_companion {
        return "subscription".to_owned();
    }
    let core_stem = core_path
        .and_then(Path::file_stem)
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

fn unique_group_name(
    stem: &str,
    outbound_tags: &HashSet<String>,
    existing_groups: &BTreeMap<String, Group>,
) -> String {
    let truncated: String = stem
        .chars()
        .scan(0usize, |len, c| {
            *len += c.len_utf8();
            (*len <= 42).then_some(c)
        })
        .collect();
    let base = if truncated.trim().is_empty() {
        "subscription".to_owned()
    } else {
        truncated
    };
    let mut name = base.clone();
    let mut index = 1usize;
    while reserved(&name) || outbound_tags.contains(&name) || existing_groups.contains_key(&name) {
        name = format!("{base}-subscription-{index}");
        index += 1;
    }
    name
}

/// Merge outbounds and proxy groups in deterministic order: `node_files` -> companion `.nodes.toml` -> inline `ProxyConfig.outbounds`,
/// resolving relative paths on every outbound against its defining file's parent directory.
pub(crate) fn merge_outbounds_from_sources(
    core_path: Option<&Path>,
    config: &mut ProxyConfig,
    snapshots: Option<&[ConfigFileSnapshot]>,
) -> Result<Vec<OutboundConfig>> {
    let companion_norm = core_path
        .map(nodes_path_for)
        .map(|p| canonicalize_or_normalize(&p).unwrap_or(p));
    let core_defined_groups: HashSet<String> = config.proxy_groups.keys().cloned().collect();
    let mut node_group_sources: HashMap<String, (Group, String)> = HashMap::new();
    let mut pending_sub_groups: Vec<(String, Vec<String>)> = Vec::new();
    let mut merged = Vec::new();

    let mut apply_parsed = |source_path: &Path, text: &str| -> Result<()> {
        let parsed = validate_nodes_text(text)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("Invalid node file {}", source_path.display()))?;
        let base = source_path.parent().unwrap_or_else(|| Path::new("."));
        let label = source_path.display().to_string();
        let mut source_tags = Vec::with_capacity(parsed.outbounds.len());
        for mut outbound in parsed.outbounds {
            source_tags.push(outbound.tag().to_owned());
            outbound.resolve_relative_paths(base);
            merged.push(outbound);
        }
        for (gname, group) in parsed.proxy_groups {
            if gname == "PROXY" {
                match config.proxy_groups.get_mut("PROXY") {
                    Some(existing) => {
                        for member in group.members {
                            if !existing.members.contains(&member) {
                                existing.members.push(member);
                            }
                        }
                    }
                    None => {
                        config.proxy_groups.insert("PROXY".into(), group);
                    }
                }
            } else if core_defined_groups.contains(&gname) {
                continue;
            } else if let Some((prev_group, prev_label)) = node_group_sources.get(&gname) {
                anyhow::ensure!(
                    prev_group == &group,
                    "conflicting proxy group `{gname}` defined in both `{prev_label}` and `{label}`"
                );
            } else {
                node_group_sources.insert(gname.clone(), (group.clone(), label.clone()));
                config.proxy_groups.insert(gname, group);
            }
        }
        if parsed.subscription.is_some() && !source_tags.is_empty() {
            let source_norm =
                canonicalize_or_normalize(source_path).unwrap_or_else(|_| source_path.to_path_buf());
            let is_companion = companion_norm
                .as_ref()
                .is_some_and(|comp| comp == &source_norm);
            pending_sub_groups.push((
                node_source_stem(core_path, source_path, is_companion),
                source_tags,
            ));
        }
        Ok(())
    };

    if let Some(snapshots) = snapshots {
        for snapshot in snapshots {
            apply_parsed(&snapshot.path, &snapshot.text)?;
        }
    } else if let Some(core_path) = core_path {
        let canonical_core = fs::canonicalize(core_path).unwrap_or_else(|_| core_path.to_path_buf());
        let core_dir = canonical_core.parent().unwrap_or_else(|| Path::new("."));
        let entries = config.node_files.clone();
        for entry in &entries {
            let resolved = astra_model::config::resolve(core_dir, entry);
            let canonical = fs::canonicalize(&resolved)
                .with_context(|| format!("Read node file {}", resolved.display()))?;
            let text = read_nodes_text(&canonical)?;
            apply_parsed(&canonical, &text)?;
        }
        let companion = nodes_path_for(&canonical_core);
        if let Some(text) = read_nodes_if_exists(&companion)? {
            apply_parsed(&companion, &text)?;
        }
    }

    let inline_base = core_path
        .and_then(Path::parent)
        .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
    for mut outbound in std::mem::take(&mut config.outbounds) {
        if let Some(base) = &inline_base {
            outbound.resolve_relative_paths(base);
        }
        merged.push(outbound);
    }

    if !pending_sub_groups.is_empty() {
        let outbound_tags: HashSet<String> = merged.iter().map(|o| o.tag().to_owned()).collect();
        synthesize_pending_subscription_groups(
            &mut config.proxy_groups,
            &outbound_tags,
            pending_sub_groups,
        );
    }
    Ok(merged)
}

fn synthesize_pending_subscription_groups(
    proxy_groups: &mut BTreeMap<String, Group>,
    outbound_tags: &HashSet<String>,
    pending_sub_groups: Vec<(String, Vec<String>)>,
) {
    for (stem, source_tags) in pending_sub_groups {
        let tag_set: HashSet<&str> = source_tags.iter().map(String::as_str).collect();
        let already_grouped = proxy_groups.iter().any(|(gname, group)| {
            group
                .members
                .iter()
                .any(|m| tag_set.contains(m.as_str()))
                || (gname != "PROXY"
                    && ((group.include_all
                        && group.filter.is_none()
                        && group.exclude_filter.is_none())
                        || group.subscription.as_deref() == Some(stem.as_str())))
        });
        let referenced_as_group = !reserved(&stem)
            && !outbound_tags.contains(&stem)
            && !proxy_groups.contains_key(&stem)
            && proxy_groups
                .values()
                .any(|group| group.members.iter().any(|m| m == &stem));
        if !already_grouped || referenced_as_group {
            let group_name = unique_group_name(&stem, outbound_tags, proxy_groups);
            proxy_groups.insert(
                group_name,
                Group {
                    mode: Mode::Select,
                    members: source_tags,
                    include_in_proxy: true,
                    ..Default::default()
                },
            );
        }
    }
}

pub(crate) fn validate_merged_bundle_in_memory(
    core_path: &Path,
    effective_core_text: &str,
    snapshots: Option<&[ConfigFileSnapshot]>,
) -> Result<()> {
    let mut config: ProxyConfig =
        toml::from_str(effective_core_text).context("invalid TOML configuration")?;
    config.validate_local()?;
    let merged = merge_outbounds_from_sources(Some(core_path), &mut config, snapshots)?;
    let tags: HashSet<String> = merged.iter().map(|o| o.tag().to_owned()).collect();
    astra_model::groups::ensure_default(&mut config.proxy_groups, &tags)
        .map_err(anyhow::Error::msg)?;
    config.proxy_groups =
        astra_model::groups::expand(&config.proxy_groups, &tags).map_err(anyhow::Error::msg)?;
    let label = core_path.display().to_string();
    let sourced: Vec<astra_model::config::SourcedOutbound<'_>> = merged
        .iter()
        .map(|outbound| astra_model::config::SourcedOutbound {
            outbound,
            source_label: label.as_str(),
        })
        .collect();
    config.validate_resolved(&sourced)?;
    Ok(())
}

pub(crate) fn overlay_bundle_node_snapshots(
    core_path: &Path,
    effective_core_text: &str,
    overrides: &[(PathBuf, String)],
) -> Result<Vec<ConfigFileSnapshot>> {
    let canonical_core = fs::canonicalize(core_path).unwrap_or_else(|_| core_path.to_path_buf());
    let core_dir = canonical_core.parent().unwrap_or_else(|| Path::new("."));
    let override_by_norm: HashMap<PathBuf, &str> = overrides
        .iter()
        .map(|(path, text)| {
            (
                canonicalize_or_normalize(path).unwrap_or_else(|_| path.clone()),
                text.as_str(),
            )
        })
        .collect();

    let mut snapshots = Vec::new();
    for entry in node_files_entries(effective_core_text) {
        let resolved = astra_model::config::resolve(core_dir, &entry);
        let norm = canonicalize_or_normalize(&resolved).unwrap_or_else(|_| resolved.clone());
        if let Some(text) = override_by_norm.get(&norm) {
            snapshots.push(ConfigFileSnapshot {
                path: norm,
                text: (*text).to_owned(),
            });
        } else {
            let canonical = fs::canonicalize(&resolved)
                .with_context(|| format!("Read node file {}", resolved.display()))?;
            let text = read_nodes_text(&canonical)?;
            snapshots.push(ConfigFileSnapshot {
                path: canonical,
                text,
            });
        }
    }
    let companion = nodes_path_for(&canonical_core);
    let companion_norm = canonicalize_or_normalize(&companion).unwrap_or_else(|_| companion.clone());
    if let Some(text) = override_by_norm.get(&companion_norm) {
        snapshots.push(ConfigFileSnapshot {
            path: companion_norm,
            text: (*text).to_owned(),
        });
    } else if let Some(text) = read_nodes_if_exists(&companion)? {
        snapshots.push(ConfigFileSnapshot {
            path: companion_norm,
            text,
        });
    }
    Ok(snapshots)
}

pub(crate) fn collect_proxy_groups_best_effort(
    core_path: &Path,
    effective_core_text: &str,
    snapshots: Option<&[ConfigFileSnapshot]>,
) -> BTreeMap<String, Group> {
    let Ok(mut config) = toml::from_str::<ProxyConfig>(effective_core_text) else {
        return BTreeMap::new();
    };
    let merged = match snapshots {
        Some(list) => list
            .iter()
            .map(|s| (s.path.clone(), s.text.clone()))
            .collect::<Vec<_>>(),
        None => collect_node_snapshots_best_effort(core_path, effective_core_text)
            .into_iter()
            .map(|s| (s.path, s.text))
            .collect::<Vec<_>>(),
    };
    let companion_norm = {
        let c = nodes_path_for(core_path);
        canonicalize_or_normalize(&c).unwrap_or(c)
    };
    let core_defined: HashSet<String> = config.proxy_groups.keys().cloned().collect();
    let mut outbound_tags: HashSet<String> = config
        .outbounds
        .iter()
        .map(|o| o.tag().to_owned())
        .collect();
    let mut pending_sub_groups = Vec::new();
    for (source_path, text) in merged {
        let Ok(parsed) = toml::from_str::<NodesConfig>(&text) else {
            continue;
        };
        let source_tags: Vec<String> = parsed.outbounds.iter().map(|o| o.tag().to_owned()).collect();
        outbound_tags.extend(source_tags.iter().cloned());
        for (gname, group) in parsed.proxy_groups {
            if gname == "PROXY" {
                match config.proxy_groups.get_mut("PROXY") {
                    Some(existing) => {
                        for m in group.members {
                            if !existing.members.contains(&m) {
                                existing.members.push(m);
                            }
                        }
                    }
                    None => {
                        config.proxy_groups.insert("PROXY".into(), group);
                    }
                }
            } else if !core_defined.contains(&gname) && !config.proxy_groups.contains_key(&gname) {
                config.proxy_groups.insert(gname, group);
            }
        }
        if parsed.subscription.is_some() && !source_tags.is_empty() {
            let norm = canonicalize_or_normalize(&source_path).unwrap_or(source_path.clone());
            let is_comp = norm == companion_norm;
            pending_sub_groups.push((
                node_source_stem(Some(core_path), &source_path, is_comp),
                source_tags,
            ));
        }
    }
    synthesize_pending_subscription_groups(
        &mut config.proxy_groups,
        &outbound_tags,
        pending_sub_groups,
    );
    config
        .proxy_groups
        .retain(|name, _| !builtin(name));
    config.proxy_groups
}

pub(crate) fn collect_outbound_tags_best_effort(
    core_path: &Path,
    effective_core_text: &str,
    snapshots: Option<&[ConfigFileSnapshot]>,
) -> Vec<String> {
    fn push_tags(text: &str, out: &mut Vec<String>) {
        if let Ok(doc) = toml::from_str::<toml::Value>(text) {
            if let Some(nodes) = doc.get("outbounds").and_then(toml::Value::as_array) {
                for node in nodes {
                    if let Some(tag) = node.get("tag").and_then(toml::Value::as_str) {
                        if !tag.is_empty() {
                            out.push(tag.to_owned());
                        }
                    }
                }
            }
        }
    }
    let mut tags = Vec::new();
    match snapshots {
        Some(list) => {
            for snap in list {
                push_tags(&snap.text, &mut tags);
            }
        }
        None => {
            for snap in collect_node_snapshots_best_effort(core_path, effective_core_text) {
                push_tags(&snap.text, &mut tags);
            }
        }
    }
    push_tags(effective_core_text, &mut tags);
    tags
}

pub(crate) fn count_outbounds_lenient(text: &str) -> usize {
    toml::from_str::<toml::Value>(text)
        .ok()
        .and_then(|doc| doc.get("outbounds").and_then(toml::Value::as_array).map(Vec::len))
        .unwrap_or(0)
}

pub(crate) fn subscription_url_lenient(text: &str) -> Option<String> {
    toml::from_str::<toml::Value>(text).ok().and_then(|doc| {
        doc.get("subscription")
            .and_then(|sub| sub.get("url"))
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_owned)
    })
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => stack.push(component),
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => stack.push(component),
            },
            Component::Normal(_) => stack.push(component),
        }
    }
    stack.iter().collect()
}

pub(crate) fn canonicalize_or_normalize(path: &Path) -> Result<PathBuf> {
    let lexical = normalize_lexical(path);
    let mut prefix = lexical.clone();
    let mut tail: Vec<OsString> = Vec::new();
    loop {
        match fs::symlink_metadata(&prefix) {
            Ok(_) => {
                let mut resolved = fs::canonicalize(&prefix)?;
                for part in tail.into_iter().rev() {
                    resolved.push(part);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let Some(name) = prefix.file_name().map(ToOwned::to_owned) else {
                    return Ok(lexical);
                };
                tail.push(name);
                if !prefix.pop() {
                    return Ok(lexical);
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn check_no_symlink_components_under(base: &Path, target: &Path) -> Result<()> {
    let Ok(rel) = target.strip_prefix(base) else {
        return Ok(());
    };
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(part) = comp else {
            continue;
        };
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                anyhow::ensure!(
                    !meta.file_type().is_symlink(),
                    crate::error::message(
                        ErrorCode::InvalidRequest,
                        format!("Symlink traversal is not allowed: {}", cur.display())
                    )
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

pub(crate) fn resolve_safe_node_target(
    raw: &Path,
    canonical_core_dir: &Path,
    canonical_config_home: &Path,
) -> Result<PathBuf> {
    let abs = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        canonical_core_dir.join(raw)
    };
    let lexical = normalize_lexical(&abs);
    if let Ok(meta) = fs::symlink_metadata(&lexical) {
        anyhow::ensure!(
            !meta.file_type().is_symlink() && meta.file_type().is_file(),
            crate::error::message(
                ErrorCode::InvalidRequest,
                format!("Node path must be a regular non-symlink file: {}", lexical.display())
            )
        );
    }
    if let Some(parent) = lexical.parent() {
        if let Ok(meta) = fs::symlink_metadata(parent) {
            anyhow::ensure!(
                !meta.file_type().is_symlink() && meta.file_type().is_dir(),
                crate::error::message(
                    ErrorCode::InvalidRequest,
                    format!("Node parent path must be a non-symlink directory: {}", parent.display())
                )
            );
        }
    }
    check_no_symlink_components_under(canonical_core_dir, &lexical)?;
    check_no_symlink_components_under(canonical_config_home, &lexical)?;

    let resolved = canonicalize_or_normalize(&abs)?;
    check_no_symlink_components_under(canonical_core_dir, &resolved)?;
    check_no_symlink_components_under(canonical_config_home, &resolved)?;
    if let Ok(meta) = fs::symlink_metadata(&resolved) {
        anyhow::ensure!(
            !meta.file_type().is_symlink() && meta.file_type().is_file(),
            crate::error::message(
                ErrorCode::InvalidRequest,
                format!("Node path must be a regular non-symlink file: {}", resolved.display())
            )
        );
    }
    if let Some(parent) = resolved.parent() {
        if let Ok(meta) = fs::symlink_metadata(parent) {
            anyhow::ensure!(
                !meta.file_type().is_symlink() && meta.file_type().is_dir(),
                crate::error::message(
                    ErrorCode::InvalidRequest,
                    format!("Node parent path must be a non-symlink directory: {}", parent.display())
                )
            );
        }
    }
    Ok(resolved)
}

#[cfg(unix)]
fn unix_access(path: &Path, mode: libc::c_int) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(c_path.as_ptr(), mode) == 0 }
}

fn is_writable_or_creatable(
    raw: &Path,
    canonical_core_dir: &Path,
    canonical_config_home: &Path,
) -> bool {
    let Ok(resolved) = resolve_safe_node_target(raw, canonical_core_dir, canonical_config_home)
    else {
        return false;
    };
    match fs::symlink_metadata(&resolved) {
        Ok(meta) => {
            if !meta.file_type().is_file() || meta.permissions().readonly() {
                return false;
            }
            #[cfg(unix)]
            {
                unix_access(&resolved, libc::W_OK)
            }
            #[cfg(not(unix))]
            {
                true
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut cur = resolved.as_path();
            while let Some(parent) = cur.parent() {
                match fs::symlink_metadata(parent) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink()
                            || !meta.file_type().is_dir()
                            || meta.permissions().readonly()
                        {
                            return false;
                        }
                        #[cfg(unix)]
                        {
                            return unix_access(parent, libc::W_OK | libc::X_OK);
                        }
                        #[cfg(not(unix))]
                        {
                            return true;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        cur = parent;
                    }
                    Err(_) => return false,
                }
            }
            false
        }
        Err(_) => false,
    }
}

pub(crate) fn canonical_config_dirs(
    core_path: &Path,
    config_home: &Path,
) -> Result<(PathBuf, PathBuf, PathBuf)> {
    let canonical_core = fs::canonicalize(core_path)
        .with_context(|| format!("Locate core configuration {}", core_path.display()))?;
    let core_dir = canonical_core
        .parent()
        .context("Core configuration needs a parent directory")?
        .to_path_buf();
    let canonical_config_home =
        canonicalize_or_normalize(config_home).unwrap_or_else(|_| config_home.to_path_buf());
    Ok((canonical_core, core_dir, canonical_config_home))
}

pub(crate) fn resolve_instance_node_path(
    core_path: &Path,
    config_home: &Path,
    requested: Option<&Path>,
    allowed_entries: &[String],
) -> Result<(PathBuf, NodeSourceKind, bool)> {
    let (canonical_core, core_dir, canonical_config_home) =
        canonical_config_dirs(core_path, config_home)?;
    let companion_raw = nodes_path_for(&canonical_core);
    let companion = resolve_safe_node_target(&companion_raw, &core_dir, &canonical_config_home)?;
    let Some(requested) = requested else {
        let writable =
            is_writable_or_creatable(&companion, &core_dir, &canonical_config_home);
        return Ok((companion, NodeSourceKind::Companion, writable));
    };
    let candidate = resolve_safe_node_target(requested, &core_dir, &canonical_config_home)?;
    if candidate == companion {
        let writable =
            is_writable_or_creatable(&companion, &core_dir, &canonical_config_home);
        return Ok((companion, NodeSourceKind::Companion, writable));
    }
    for entry in allowed_entries {
        let allowed_raw = astra_model::config::resolve(&core_dir, entry);
        if let Ok(allowed) =
            resolve_safe_node_target(&allowed_raw, &core_dir, &canonical_config_home)
        {
            if candidate == allowed {
                let writable =
                    is_writable_or_creatable(&candidate, &core_dir, &canonical_config_home);
                return Ok((candidate, NodeSourceKind::External, writable));
            }
        }
    }
    anyhow::bail!(crate::error::message(
        ErrorCode::InvalidRequest,
        format!(
            "Node path {} is not declared by this instance",
            requested.display()
        )
    ))
}

pub(crate) fn node_sources_for(
    core_path: &Path,
    config_home: &Path,
) -> Result<Vec<NodeSourceInfo>> {
    let (canonical_core, core_dir, canonical_config_home) =
        canonical_config_dirs(core_path, config_home)?;
    let core_text = read_effective_config(&canonical_core, CoreKind::Core)?;
    let companion_raw = nodes_path_for(&canonical_core);
    let companion = canonicalize_or_normalize(&companion_raw)?;
    let companion_exists = fs::symlink_metadata(&companion)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_file());
    let companion_meta = if companion_exists {
        read_nodes_text(&companion)
            .map(|text| (count_outbounds_lenient(&text), subscription_url_lenient(&text)))
            .unwrap_or((0, None))
    } else {
        (0, None)
    };
    let companion_writable =
        is_writable_or_creatable(&companion, &core_dir, &canonical_config_home);
    let companion_name = companion
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "nodes.toml".into());

    let mut sources = vec![NodeSourceInfo {
        path: companion,
        relative_or_name: companion_name,
        kind: NodeSourceKind::Companion,
        exists: companion_exists,
        writable: companion_writable,
        outbound_count: companion_meta.0,
        subscription_url: companion_meta.1,
    }];

    for entry in node_files_entries(&core_text) {
        let raw = astra_model::config::resolve(&core_dir, &entry);
        match resolve_safe_node_target(&raw, &core_dir, &canonical_config_home) {
            Ok(resolved) => {
                let exists = fs::symlink_metadata(&resolved).is_ok_and(|meta| {
                    !meta.file_type().is_symlink() && meta.file_type().is_file()
                });
                let writable =
                    is_writable_or_creatable(&resolved, &core_dir, &canonical_config_home);
                let (outbound_count, subscription_url) = if exists {
                    read_nodes_text(&resolved)
                        .map(|text| (count_outbounds_lenient(&text), subscription_url_lenient(&text)))
                        .unwrap_or((0, None))
                } else {
                    (0, None)
                };
                sources.push(NodeSourceInfo {
                    path: resolved,
                    relative_or_name: entry,
                    kind: NodeSourceKind::External,
                    exists,
                    writable,
                    outbound_count,
                    subscription_url,
                });
            }
            Err(_) => {
                sources.push(NodeSourceInfo {
                    path: normalize_lexical(&raw),
                    relative_or_name: entry,
                    kind: NodeSourceKind::External,
                    exists: false,
                    writable: false,
                    outbound_count: 0,
                    subscription_url: None,
                });
            }
        }
    }
    Ok(sources)
}

fn read_subscription_overlay_best_effort(
    runtime_dir: &Path,
    canonical_core: &Path,
) -> Option<SubscriptionOverlayCache> {
    let runtime = astra_platform::storage::runtime_path_in(
        runtime_dir,
        canonical_core,
        "subscriptions",
    )
    .ok()?;
    let cache_path = if runtime.exists() {
        runtime
    } else {
        canonical_core.with_extension("subscription-cache.json")
    };
    let mut bytes = Vec::new();
    fs::File::open(cache_path)
        .ok()?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 16 * 1024 * 1024 {
        return None;
    }
    let cache: SubscriptionOverlayCache = serde_json::from_slice(&bytes).ok()?;
    (cache.version == SubscriptionOverlayCache::VERSION).then_some(cache)
}

pub(crate) fn migrate_legacy_subscriptions_if_needed(
    core_path: &Path,
    state_home: &Path,
    config_home: &Path,
    runtime_dir: &Path,
    instance_name: Option<&str>,
) -> Result<bool> {
    let meta = match fs::symlink_metadata(core_path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() || meta.permissions().readonly()
    {
        return Ok(false);
    }
    let (canonical_core, core_dir, canonical_config_home) =
        canonical_config_dirs(core_path, config_home)?;
    if !is_writable_or_creatable(&canonical_core, &core_dir, &canonical_config_home) {
        return Ok(false);
    }
    let core_text = read_config(&canonical_core)?;
    let Ok(parsed) = toml::from_str::<toml::Value>(&core_text) else {
        return Ok(false);
    };
    let has_subs = parsed
        .get("subscriptions")
        .and_then(toml::Value::as_table)
        .is_some_and(|t| !t.is_empty());
    let has_legacy = parsed.get("subscription").is_some();
    if !has_subs && !has_legacy {
        return Ok(false);
    }

    let mut reserved_file_names = HashSet::new();
    if let Ok(entries) = fs::read_dir(&core_dir) {
        for entry in entries.flatten() {
            reserved_file_names.insert(entry.file_name().to_string_lossy().into_owned());
        }
    }
    for entry in node_files_entries(&core_text) {
        reserved_file_names.insert(entry);
    }

    let core_stem = canonical_core
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("core");
    let overlay = read_subscription_overlay_best_effort(runtime_dir, &canonical_core);
    let Some(migrated) = astra_convert::subscription::migrate_subscriptions_to_node_files(
        core_stem,
        &core_text,
        &reserved_file_names,
        overlay.as_ref(),
    )?
    else {
        return Ok(false);
    };

    let mut targets: Vec<(PathBuf, String)> = Vec::with_capacity(migrated.node_files.len());
    for nf in &migrated.node_files {
        let raw_target = core_dir.join(&nf.file_name);
        let safe_target =
            resolve_safe_node_target(&raw_target, &core_dir, &canonical_config_home)?;
        anyhow::ensure!(
            is_writable_or_creatable(&safe_target, &core_dir, &canonical_config_home),
            crate::error::message(
                ErrorCode::InvalidRequest,
                format!("Migrated node file {} is not writable", safe_target.display())
            )
        );
        anyhow::ensure!(
            matches!(fs::symlink_metadata(&safe_target), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
            "Migrated node file {} already exists",
            safe_target.display()
        );
        targets.push((safe_target, nf.nodes_toml.clone()));
    }

    let backups = state_home.join("backups");
    private_dir(&backups)?;
    let backup_name = instance_name.unwrap_or(core_stem);
    let companion = canonicalize_or_normalize(&nodes_path_for(&canonical_core))?;
    let backup_path = backup_path_for(
        &backups,
        backup_name,
        FileScope::Config,
        &canonical_core,
        &companion,
    );
    atomic_write(&backup_path, core_text.as_bytes())?;

    let mut written = Vec::with_capacity(targets.len());
    for (target_path, nodes_toml) in &targets {
        if let Err(error) = atomic_write(target_path, nodes_toml.as_bytes()) {
            for created in &written {
                let _ = fs::remove_file(created);
            }
            return Err(error.into());
        }
        written.push(target_path.clone());
    }
    if let Err(error) = atomic_write(&canonical_core, migrated.core_toml.as_bytes()) {
        for created in &written {
            let _ = fs::remove_file(created);
        }
        return Err(error.into());
    }
    Ok(true)
}

pub(crate) fn backup_path_for(
    backups_dir: &Path,
    instance_name: &str,
    scope: FileScope,
    target_path: &Path,
    companion_path: &Path,
) -> PathBuf {
    match scope {
        FileScope::Config => backups_dir.join(format!("{instance_name}.toml.bak")),
        FileScope::Routing => backups_dir.join(format!("{instance_name}.routing.toml.bak")),
        FileScope::Nodes => {
            if target_path == companion_path {
                backups_dir.join(format!("{instance_name}.nodes.toml.bak"))
            } else {
                let hash = sha2::Sha256::digest(target_path.to_string_lossy().as_bytes());
                let hash8 = format!(
                    "{:02x}{:02x}{:02x}{:02x}",
                    hash[0], hash[1], hash[2], hash[3]
                );
                backups_dir.join(format!("{instance_name}.node.{hash8}.toml.bak"))
            }
        }
    }
}

pub(crate) fn collect_declared_node_files_union(
    disk_core_effective: &str,
    candidate_core_effective: Option<&str>,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for text in candidate_core_effective
        .into_iter()
        .chain(std::iter::once(disk_core_effective))
    {
        for entry in node_files_entries(text) {
            if seen.insert(entry.clone()) {
                entries.push(entry);
            }
        }
    }
    entries
}
