use super::*;
use astra_ipc::management::v2::{ErrorCode, FileScope, NodeSourceInfo, NodeSourceKind};
use astra_model::{
    config::{
        nodes::{nodes_path_for, nodes_template, NodesConfig},
        protocol::OutboundConfig,
        proxy::ProxyConfig,
        NODES_DOCUMENT_LIMIT,
    },
    control::ConfigFileSnapshot,
};
use sha2::Digest;
use std::{
    collections::HashSet,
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
        if count_outbounds_lenient(&text) > 0 {
            return true;
        }
    }
    for entry in node_files_entries(effective_core_text) {
        let resolved = astra_model::config::resolve(core_dir, &entry);
        if let Ok(Some(text)) = read_nodes_if_exists(&resolved) {
            if count_outbounds_lenient(&text) > 0 {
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

/// Merge outbounds in deterministic order: `node_files` -> companion `.nodes.toml` -> inline `ProxyConfig.outbounds`,
/// resolving relative paths on every outbound against its defining file's parent directory.
pub(crate) fn merge_outbounds_from_sources(
    core_path: Option<&Path>,
    config: &mut ProxyConfig,
    snapshots: Option<&[ConfigFileSnapshot]>,
) -> Result<Vec<OutboundConfig>> {
    let mut merged = Vec::new();
    if let Some(snapshots) = snapshots {
        for snapshot in snapshots {
            let parsed: NodesConfig = toml::from_str(&snapshot.text)
                .with_context(|| format!("Invalid node file {}", snapshot.path.display()))?;
            let base = snapshot.path.parent().unwrap_or_else(|| Path::new("."));
            for mut outbound in parsed.outbounds {
                outbound.resolve_relative_paths(base);
                merged.push(outbound);
            }
        }
    } else if let Some(core_path) = core_path {
        let canonical_core = fs::canonicalize(core_path).unwrap_or_else(|_| core_path.to_path_buf());
        let core_dir = canonical_core.parent().unwrap_or_else(|| Path::new("."));
        for entry in &config.node_files {
            let resolved = astra_model::config::resolve(core_dir, entry);
            let canonical = fs::canonicalize(&resolved)
                .with_context(|| format!("Read node file {}", resolved.display()))?;
            let text = read_nodes_text(&canonical)?;
            let parsed: NodesConfig = toml::from_str(&text)
                .with_context(|| format!("Invalid node file {}", canonical.display()))?;
            let base = canonical.parent().unwrap_or(core_dir);
            for mut outbound in parsed.outbounds {
                outbound.resolve_relative_paths(base);
                merged.push(outbound);
            }
        }
        let companion = nodes_path_for(&canonical_core);
        if let Some(text) = read_nodes_if_exists(&companion)? {
            let parsed: NodesConfig = toml::from_str(&text)
                .with_context(|| format!("Invalid node file {}", companion.display()))?;
            let base = companion.parent().unwrap_or(core_dir);
            for mut outbound in parsed.outbounds {
                outbound.resolve_relative_paths(base);
                merged.push(outbound);
            }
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
    Ok(merged)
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
    let companion_count = if companion_exists {
        read_nodes_text(&companion)
            .map(|text| count_outbounds_lenient(&text))
            .unwrap_or(0)
    } else {
        0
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
        outbound_count: companion_count,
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
                let outbound_count = if exists {
                    read_nodes_text(&resolved)
                        .map(|text| count_outbounds_lenient(&text))
                        .unwrap_or(0)
                } else {
                    0
                };
                sources.push(NodeSourceInfo {
                    path: resolved,
                    relative_or_name: entry,
                    kind: NodeSourceKind::External,
                    exists,
                    writable,
                    outbound_count,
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
                });
            }
        }
    }
    Ok(sources)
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
