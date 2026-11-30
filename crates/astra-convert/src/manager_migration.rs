use anyhow::{ensure, Context, Result};
use toml_edit::{DocumentMut, Item, Table};

/// Convert local manager declarations only. Check everything that will be
/// removed before editing so an error leaves the caller's document intact.
pub fn normalize_manager_fields(doc: &mut DocumentMut) -> Result<bool> {
    if let Some(role) = doc.get("role") {
        ensure!(
            role.as_str() == Some("agent"),
            "only role='agent' can migrate to local management"
        );
    }
    for (section, item) in doc.iter() {
        let keys: &[&str] = match section {
            "role" => continue,
            "storage" => &["state_dir", "config_dir", "bin_dir", "runtime_dir"],
            "agent" => &["id", "name"],
            "local_ipc" => &["endpoint"],
            "limits" => &[
                "concurrent_tasks",
                "event_buffer",
                "ipc_connections",
                "upload_bytes",
            ],
            "upstream" => &["enabled", "agent_id", "name"],
            "web" => &["enabled"],
            _ => anyhow::bail!("unsupported manager configuration section"),
        };
        let table = item
            .as_table_like()
            .with_context(|| format!("manager {section} must be a table"))?;
        if matches!(section, "upstream" | "web") {
            ensure!(
                doc.contains_key("role"),
                "legacy {section} requires role='agent'"
            );
            ensure!(
                table
                    .get("enabled")
                    .is_none_or(|v| v.as_bool() == Some(false)),
                "only disabled {section} can migrate to local management"
            );
        }
        ensure!(
            table.iter().all(|(k, _)| keys.contains(&k)),
            "unsupported field in manager {section}"
        );
    }
    let field = |section: &str, key: &str| doc.get(section)?.as_table_like()?.get(key);
    let string = |section: &str, key: &str| -> Result<Option<&str>> {
        field(section, key)
            .map(|v| {
                v.as_str()
                    .with_context(|| format!("{section}.{key} must be a string"))
            })
            .transpose()
    };
    let agent_name = string("agent", "name")?;
    let upstream_name = string("upstream", "name")?;
    if let (Some(a), Some(b)) = (agent_name, upstream_name) {
        ensure!(a == b, "conflicting agent.name and upstream.name");
    }
    let agent_id = string("agent", "id")?;
    let upstream_id = string("upstream", "agent_id")?;
    if let (Some(a), Some(b)) = (agent_id, upstream_id) {
        ensure!(a == b, "conflicting agent.id and upstream.agent_id");
    }
    if doc.contains_key("role") {
        ensure!(
            upstream_id
                .or(agent_id)
                .is_some_and(|id| !id.trim().is_empty() && id.len() <= 80),
            "stable upstream.agent_id or agent.id is required for legacy local management"
        );
    }
    if let Some(limit) = field("limits", "upload_bytes") {
        ensure!(
            limit
                .as_integer()
                .is_some_and(|n| (1..=4_294_967_296).contains(&n)),
            "limits.upload_bytes must be an integer in 1..4294967296"
        );
    }

    let changed = doc.contains_key("role")
        || agent_name.is_some()
        || field("limits", "upload_bytes").is_some();
    if !changed {
        return Ok(false);
    }
    if agent_id.is_none() {
        if let Some(id) = upstream_id.map(str::to_owned) {
            let agent = doc.entry("agent").or_insert(Item::Table(Table::new()));
            agent
                .as_table_like_mut()
                .unwrap()
                .insert("id", toml_edit::value(id));
        }
    }
    for (section, key) in [("agent", "name"), ("limits", "upload_bytes")] {
        if let Some(table) = doc.get_mut(section).and_then(Item::as_table_like_mut) {
            table.remove(key);
        }
    }
    for section in ["role", "upstream", "web"] {
        doc.remove(section);
    }
    Ok(true)
}

#[cfg(test)]
#[path = "test/manager_migration_test.rs"]
mod tests;
