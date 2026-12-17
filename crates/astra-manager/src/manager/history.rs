//! Per-profile configuration snapshot history (max 32 revisions, 0o600), rollback, and dry-run diffing.
use super::*;
use astra_ipc::management::v2::{
    BundleFileWrite, ConfigRevisionInfo, DryRunOutcome, EffectKind, ErrorCode, FileDiff, FileScope,
    SaveOutcome, SaveState,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub(crate) const MAX_HISTORY_REVISIONS: usize = 32;
pub(crate) const TOTAL_BUNDLE_LIMIT: usize = astra_model::config::NODES_DOCUMENT_LIMIT;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapshotFile {
    scope: FileScope,
    path: PathBuf,
    existed: bool,
    text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapshotRecord {
    revision: u64,
    created_at_ms: u64,
    summary: String,
    files: Vec<SnapshotFile>,
}

fn history_dir(state_dir: &Path, instance: &str) -> Result<PathBuf> {
    validate_name(instance)?;
    Ok(state_dir.join("history").join(instance))
}

fn revision_path(dir: &Path, revision: u64) -> PathBuf {
    dir.join(format!("rev_{revision:08}.json"))
}

fn parse_revision_file(path: &Path) -> Option<u64> {
    let stem = path.file_stem()?.to_str()?;
    let num = stem.strip_prefix("rev_")?;
    num.parse::<u64>().ok()
}

pub(crate) fn record_snapshot(
    state_dir: &Path,
    instance: &str,
    core_path: &Path,
    summary: &str,
    extra_targets: &[(FileScope, PathBuf)],
) -> Result<u64> {
    let dir = history_dir(state_dir, instance)?;
    private_dir(&dir)?;

    let mut existing_revs: Vec<(u64, PathBuf)> = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if let Some(rev) = parse_revision_file(&p) {
                existing_revs.push((rev, p));
            }
        }
    }
    existing_revs.sort_by_key(|(rev, _)| *rev);
    let next_rev = existing_revs.last().map_or(1, |(r, _)| r + 1);

    let canonical_core = fs::canonicalize(core_path).unwrap_or_else(|_| core_path.to_path_buf());
    let routing_path = astra_model::config::routing::routing_path_for(&canonical_core);
    let companion_nodes = astra_model::config::nodes::nodes_path_for(&canonical_core);

    let mut targets: Vec<(FileScope, PathBuf)> = vec![
        (FileScope::Config, canonical_core),
        (FileScope::Routing, routing_path),
        (FileScope::Nodes, companion_nodes),
    ];
    for (scope, path) in extra_targets {
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        if !targets.iter().any(|(_, p)| *p == canonical) {
            targets.push((*scope, canonical));
        }
    }

    let mut files = Vec::new();
    for (scope, path) in targets {
        let (existed, text) = match fs::symlink_metadata(&path) {
            Ok(_) => {
                let text = match scope {
                    FileScope::Nodes => nodes::read_nodes_text(&path)?,
                    FileScope::Config | FileScope::Routing => read_config(&path)?,
                };
                (true, text)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (false, String::new()),
            Err(e) => return Err(e.into()),
        };
        files.push(SnapshotFile {
            scope,
            path,
            existed,
            text,
        });
    }

    let record = SnapshotRecord {
        revision: next_rev,
        created_at_ms: crate::registry::now(),
        summary: summary.to_owned(),
        files,
    };
    let dest = revision_path(&dir, next_rev);
    let encoded = serde_json::to_vec(&record)?;
    atomic_write(&dest, &encoded)?;
    let _ = set_private(&dest, 0o600);

    // Prune oldest revisions beyond MAX_HISTORY_REVISIONS.
    if existing_revs.len() + 1 > MAX_HISTORY_REVISIONS {
        let to_remove = existing_revs.len() + 1 - MAX_HISTORY_REVISIONS;
        for (_, old_path) in existing_revs.into_iter().take(to_remove) {
            let _ = fs::remove_file(old_path);
        }
    }
    Ok(next_rev)
}

pub(crate) fn list_history(state_dir: &Path, instance: &str) -> Result<Vec<ConfigRevisionInfo>> {
    let dir = history_dir(state_dir, instance)?;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if parse_revision_file(&path).is_none() {
            continue;
        }
        let Ok(bytes) = astra_platform::storage::read_bounded(&path, 4 * 1024 * 1024) else {
            continue;
        };
        if let Ok(record) = serde_json::from_slice::<SnapshotRecord>(&bytes) {
            records.push(record);
        }
    }
    records.sort_by(|a, b| b.revision.cmp(&a.revision));
    Ok(records
        .into_iter()
        .map(|r| ConfigRevisionInfo {
            revision: r.revision,
            created_at_ms: r.created_at_ms,
            summary: r.summary,
            files: r
                .files
                .into_iter()
                .filter(|f| f.existed)
                .map(|f| {
                    f.path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("config")
                        .to_owned()
                })
                .collect(),
        })
        .collect())
}

fn load_revision(state_dir: &Path, instance: &str, revision: u64) -> Result<SnapshotRecord> {
    let dir = history_dir(state_dir, instance)?;
    let path = revision_path(&dir, revision);
    let bytes = astra_platform::storage::read_bounded(&path, 4 * 1024 * 1024).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            crate::error::message(
                ErrorCode::NotFound,
                format!("Revision {revision} not found for {instance}"),
            )
        } else {
            anyhow::Error::new(e)
        }
    })?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// Compute a readable unified diff between `old` and `new`.
pub(crate) fn unified_diff(label: &str, old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut out = format!("--- a/{label}\n+++ b/{label}\n");

    // Trim common prefix/suffix to keep LCS small and fast.
    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix + prefix < old_lines.len()
        && suffix + prefix < new_lines.len()
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];

    if old_mid.len().saturating_mul(new_mid.len()) <= 250_000 {
        let m = old_mid.len();
        let n = new_mid.len();
        let mut dp = vec![0u32; (m + 1) * (n + 1)];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * (n + 1) + j] = if old_mid[i] == new_mid[j] {
                    dp[(i + 1) * (n + 1) + (j + 1)] + 1
                } else {
                    dp[(i + 1) * (n + 1) + j].max(dp[i * (n + 1) + (j + 1)])
                };
            }
        }
        let ctx_start = prefix.saturating_sub(3);
        let ctx_end_old = (old_lines.len() - suffix + 3).min(old_lines.len());
        let ctx_end_new = (new_lines.len() - suffix + 3).min(new_lines.len());
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            ctx_start + 1,
            ctx_end_old.saturating_sub(ctx_start),
            ctx_start + 1,
            ctx_end_new.saturating_sub(ctx_start)
        ));
        for line in &old_lines[ctx_start..prefix] {
            out.push(' ');
            out.push_str(line);
            out.push('\n');
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if old_mid[i] == new_mid[j] {
                out.push(' ');
                out.push_str(old_mid[i]);
                out.push('\n');
                i += 1;
                j += 1;
            } else if dp[(i + 1) * (n + 1) + j] >= dp[i * (n + 1) + (j + 1)] {
                out.push('-');
                out.push_str(old_mid[i]);
                out.push('\n');
                i += 1;
            } else {
                out.push('+');
                out.push_str(new_mid[j]);
                out.push('\n');
                j += 1;
            }
        }
        while i < m {
            out.push('-');
            out.push_str(old_mid[i]);
            out.push('\n');
            i += 1;
        }
        while j < n {
            out.push('+');
            out.push_str(new_mid[j]);
            out.push('\n');
            j += 1;
        }
        let tail_start = old_lines.len() - suffix;
        for line in &old_lines[tail_start..ctx_end_old] {
            out.push(' ');
            out.push_str(line);
            out.push('\n');
        }
    } else {
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            prefix + 1,
            old_mid.len(),
            prefix + 1,
            new_mid.len()
        ));
        for line in old_mid {
            out.push('-');
            out.push_str(line);
            out.push('\n');
        }
        for line in new_mid {
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn requires_restart_for_config(old_text: &str, new_text: &str) -> bool {
    let Ok(old_cfg) = toml::from_str::<astra_model::config::proxy::ProxyConfig>(old_text) else {
        return true;
    };
    let Ok(new_cfg) = toml::from_str::<astra_model::config::proxy::ProxyConfig>(new_text) else {
        return true;
    };
    old_cfg.socks5_listen != new_cfg.socks5_listen
        || old_cfg.http_listen != new_cfg.http_listen
        || old_cfg.mixed_listen != new_cfg.mixed_listen
        || old_cfg.tun != new_cfg.tun
        || old_cfg.tproxy != new_cfg.tproxy
        || old_cfg.redirect != new_cfg.redirect
        || old_cfg.egress != new_cfg.egress
        || old_cfg.process_bindings != new_cfg.process_bindings
}

impl Manager {
    pub(crate) fn config_history(&self, name: &str) -> Result<Vec<ConfigRevisionInfo>> {
        self.registered_instance(name)?;
        list_history(&self.home, name)
    }

    pub(crate) fn dry_run_save(
        &self,
        name: &str,
        files: Vec<BundleFileWrite>,
    ) -> Result<DryRunOutcome> {
        if files.is_empty() {
            return Ok(DryRunOutcome {
                valid: false,
                effect: EffectKind::Rejected,
                total_bytes: 0,
                message: "Dry-run save requires at least one file".into(),
                errors: vec!["Bundle save requires at least one file".into()],
                diffs: Vec::new(),
            });
        }

        let instance = self.registered_instance(name)?;
        let (canonical_core, core_dir, canonical_config_home) =
            nodes::canonical_config_dirs(&instance.config, &self.config_home)?;
        let disk_core_raw = read_config(&canonical_core).unwrap_or_default();
        let disk_core_effective = read_effective_config(&canonical_core).unwrap_or_default();
        let canonical_routing = nodes::resolve_safe_node_target(
            &astra_model::config::routing::routing_path_for(&canonical_core),
            &core_dir,
            &canonical_config_home,
        )?;
        let disk_routing_raw = read_config(&canonical_routing).unwrap_or_default();

        let mut errors = Vec::new();
        let mut diffs = Vec::new();
        let mut seen_paths = HashSet::new();
        let mut total_bytes = 0usize;
        let mut candidate_core: Option<String> = None;
        let mut candidate_routing: Option<String> = None;
        let mut node_overrides: Vec<(PathBuf, String)> = Vec::new();

        for entry in files {
            let bytes = entry.text.len();
            total_bytes = total_bytes.saturating_add(bytes);
            match entry.scope {
                FileScope::Config => {
                    if candidate_core.is_some() {
                        errors.push("Duplicate Config target in bundle".into());
                    }
                    if bytes > CONFIG_LIMIT {
                        errors.push(format!(
                            "Config exceeds 480 KiB limit ({bytes} > {CONFIG_LIMIT})"
                        ));
                    }
                    if !seen_paths.insert(canonical_core.clone()) {
                        errors.push("Duplicate target path for Config".into());
                    }
                    let current = entry.original.as_deref().unwrap_or(&disk_core_raw);
                    let label = canonical_core
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("config.toml");
                    diffs.push(FileDiff {
                        scope: FileScope::Config,
                        path: Some(canonical_core.clone()),
                        bytes,
                        diff: unified_diff(label, current, &entry.text),
                    });
                    match astra_platform::config_migration::core(&entry.text) {
                        Ok(migrated) => {
                            if let Err(err) = astra_model::config::validate_core_text(&migrated) {
                                errors.push(format!("Config invalid: {err:#}"));
                            }
                            candidate_core = Some(migrated.into_owned());
                        }
                        Err(err) => errors.push(format!("Config migration failed: {err:#}")),
                    }
                }
                FileScope::Routing => {
                    if bytes > CONFIG_LIMIT {
                        errors.push(format!(
                            "Routing config exceeds 480 KiB limit ({bytes} > {CONFIG_LIMIT})"
                        ));
                    }
                    if !seen_paths.insert(canonical_routing.clone()) {
                        errors.push("Duplicate target path for Routing".into());
                    }
                    let current = entry.original.as_deref().unwrap_or(&disk_routing_raw);
                    let label = canonical_routing
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("routing.toml");
                    diffs.push(FileDiff {
                        scope: FileScope::Routing,
                        path: Some(canonical_routing.clone()),
                        bytes,
                        diff: unified_diff(label, current, &entry.text),
                    });
                    if let Err(err) = astra_model::config::validate_routing_text(&entry.text) {
                        errors.push(format!("Routing invalid: {err:#}"));
                    }
                    candidate_routing = Some(entry.text);
                }
                FileScope::Nodes => {
                    if bytes > TOTAL_BUNDLE_LIMIT {
                        errors.push(format!(
                            "Nodes config exceeds 2 MiB limit ({bytes} > {TOTAL_BUNDLE_LIMIT})"
                        ));
                    }
                    let allowed = nodes::collect_declared_node_files_union(
                        &disk_core_effective,
                        candidate_core.as_deref(),
                    );
                    match nodes::resolve_instance_node_path(
                        &canonical_core,
                        &self.config_home,
                        entry.path.as_deref(),
                        &allowed,
                    ) {
                        Ok((target, _kind, writable)) => {
                            if !writable {
                                errors.push(format!("Node file {} is not writable", target.display()));
                            }
                            if !seen_paths.insert(target.clone()) {
                                errors.push(format!(
                                    "Duplicate target file in bundle: {}",
                                    target.display()
                                ));
                            }
                            let current = entry
                                .original
                                .clone()
                                .or_else(|| nodes::read_nodes_if_exists(&target).ok().flatten())
                                .unwrap_or_default();
                            let label = target
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("nodes.toml");
                            diffs.push(FileDiff {
                                scope: FileScope::Nodes,
                                path: Some(target.clone()),
                                bytes,
                                diff: unified_diff(label, &current, &entry.text),
                            });
                            if let Err(err) = astra_model::config::nodes::validate_nodes_text(&entry.text) {
                                errors.push(format!("Nodes invalid: {err}"));
                            }
                            node_overrides.push((target, entry.text));
                        }
                        Err(err) => errors.push(format!("Nodes path error: {err:#}")),
                    }
                }
            }
        }

        if total_bytes > TOTAL_BUNDLE_LIMIT {
            errors.push(format!(
                "Total bundle size exceeds 2 MiB limit ({total_bytes} > {TOTAL_BUNDLE_LIMIT})"
            ));
        }

        if errors.is_empty() {
            let effective_core = match candidate_core.as_deref() {
                Some(text) => astra_platform::config_migration::core_for_host(text)
                    .map(|(cow, _)| cow.into_owned())
                    .unwrap_or_else(|_| text.to_owned()),
                None => disk_core_effective.clone(),
            };
            if let Ok(snapshots) =
                nodes::overlay_bundle_node_snapshots(&canonical_core, &effective_core, &node_overrides)
            {
                if let Err(err) = nodes::validate_merged_bundle_in_memory(
                    &canonical_core,
                    &effective_core,
                    Some(&snapshots),
                ) {
                    errors.push(format!("Merged bundle invalid: {err:#}"));
                }
                if let Some(routing_text) = &candidate_routing {
                    if let Ok(routing_cfg) =
                        toml::from_str::<astra_model::config::routing::RoutingConfig>(routing_text)
                    {
                        if let Ok(proxy_cfg) =
                            toml::from_str::<astra_model::config::proxy::ProxyConfig>(&effective_core)
                        {
                            let mut outbounds = proxy_cfg.outbounds;
                            let mut groups = proxy_cfg.proxy_groups;
                            for snap in &snapshots {
                                if let Ok(nc) =
                                    toml::from_str::<astra_model::config::nodes::NodesConfig>(&snap.text)
                                {
                                    outbounds.extend(nc.outbounds);
                                    for (k, v) in nc.proxy_groups {
                                        groups.entry(k).or_insert(v);
                                    }
                                }
                            }
                            if let Err(err) = routing_cfg.validate_actions(&outbounds, &groups) {
                                errors.push(format!("Routing action invalid: {err:#}"));
                            }
                        }
                    }
                }
            }
        }

        if !errors.is_empty() {
            return Ok(DryRunOutcome {
                valid: false,
                effect: EffectKind::Rejected,
                total_bytes,
                message: errors.join("; "),
                errors,
                diffs,
            });
        }

        let running = self.running.contains_key(name);
        let restart_required = running
            && candidate_core
                .as_deref()
                .is_some_and(|next| requires_restart_for_config(&disk_core_raw, next));
        let (effect, message) = if !running {
            (
                EffectKind::NextStart,
                "Configuration valid; instance is stopped, changes apply on next start".into(),
            )
        } else if restart_required {
            (
                EffectKind::NextStart,
                "Configuration valid; listener/TUN changes require restart to take effect".into(),
            )
        } else {
            (
                EffectKind::Applied,
                "Configuration valid; changes apply immediately via hot reload".into(),
            )
        };
        Ok(DryRunOutcome {
            valid: true,
            effect,
            total_bytes,
            message,
            errors,
            diffs,
        })
    }

    pub(crate) async fn rollback(&mut self, name: &str, revision: u64) -> Result<SaveOutcome> {
        let instance = self.instance(name)?;
        let record = load_revision(&self.home, name, revision)?;
        let extra_targets: Vec<(FileScope, PathBuf)> = record
            .files
            .iter()
            .map(|f| (f.scope, f.path.clone()))
            .collect();

        // Snapshot current state before restoring so rollback itself is reversible.
        record_snapshot(
            &self.home,
            name,
            &instance.config,
            &format!("Before rollback to r{revision}"),
            &extra_targets,
        )?;

        let mut prev_state = Vec::with_capacity(record.files.len());
        for file in &record.files {
            let prev = match fs::symlink_metadata(&file.path) {
                Ok(_) => Some(match file.scope {
                    FileScope::Nodes => nodes::read_nodes_text(&file.path)?,
                    FileScope::Config | FileScope::Routing => read_config(&file.path)?,
                }),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            prev_state.push((file.path.clone(), prev));
        }

        let mut written = Vec::new();
        for (idx, file) in record.files.iter().enumerate() {
            let res = if file.existed {
                if let Some(parent) = file.path.parent() {
                    private_dir(parent)?;
                }
                atomic_write(&file.path, file.text.as_bytes())
            } else {
                match fs::remove_file(&file.path) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(e.into()),
                }
            };
            if let Err(err) = res {
                let _ = Self::restore_written_slice(&prev_state, &written);
                return Err(err.into());
            }
            written.push(idx);
        }

        let running = self.running.contains_key(name);
        if running {
            if let Err(err) = self.reload_with_options(name, &instance.config, true).await {
                if let Err(restore) = Self::restore_written_slice(&prev_state, &written) {
                    return Err(crate::save::failed(
                        SaveState::RecoveryFailed,
                        None,
                        None,
                        format!("Rollback reload failed: {err:#}; restoration failed: {restore:#}"),
                    ));
                }
                if let Err(restore) = self.reload_with_options(name, &instance.config, true).await {
                    return Err(crate::save::failed(
                        SaveState::OutcomeUnknown,
                        Some(false),
                        None,
                        format!("Rollback reload failed: {err:#}; files restored but runtime unconfirmed: {restore:#}"),
                    ));
                }
                return Err(crate::save::failed(
                    SaveState::Restored,
                    Some(false),
                    Some(false),
                    format!("Rollback reload failed: {err:#}; previous files and runtime restored"),
                ));
            }
        }
        self.notify();
        let _ = self.state.emit_event(
            None,
            "health_changed",
            &format!("Profile {name} rolled back to revision {revision}"),
            Some(astra_ipc::management::v2::EventPayload::HealthChanged {
                instance: name.to_owned(),
            }),
        );
        Ok(crate::save::outcome(
            if running {
                SaveState::Applied
            } else {
                SaveState::NextStart
            },
            Some(true),
            Some(running),
            format!(
                "Rolled back to revision {revision}{}",
                if running { " and hot reloaded" } else { " (applies on next start)" }
            ),
        ))
    }
}
