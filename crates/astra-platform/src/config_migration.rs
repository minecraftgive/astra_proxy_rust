//! Launch the converter shipped with the current installation for legacy TOML.
use anyhow::{ensure, Context, Result};
use astra_model::config::DOCUMENT_LIMIT;
use std::{
    borrow::Cow,
    io::{Seek, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub fn core(source: &str) -> Result<Cow<'_, str>> {
    migrate(source, Kind::Core)
}

/// Prepare an in-memory profile for this host. Keep the original for editing and digests.
pub fn core_for_host(source: &str) -> Result<(Cow<'_, str>, Option<String>)> {
    let mut table = fields(source, "invalid configuration TOML")?;
    let effective = migrate_table(source, Kind::Core, &table)?;
    if let Cow::Owned(converted) = &effective {
        table = fields(converted, "invalid migrated configuration TOML")?;
    }
    let ignored = astra_model::document::Platform::current().filter_core_options(&mut table);
    if ignored.is_empty() {
        return Ok((effective, None));
    }
    let warning = format!(
        "Ignoring unsupported configuration on {}: {}",
        std::env::consts::OS,
        ignored.join(", ")
    );
    Ok((Cow::Owned(toml::to_string(&table)?), Some(warning)))
}

/// Prepare an in-memory profile table for this host without serializing back to TOML.
/// Keep the original source text for editing and digests.
pub fn core_table_for_host(source: &str) -> Result<(toml::Table, Option<String>)> {
    let mut table = fields(source, "invalid configuration TOML")?;
    let effective = migrate_table(source, Kind::Core, &table)?;
    if let Cow::Owned(converted) = &effective {
        table = fields(converted, "invalid migrated configuration TOML")?;
    }
    let ignored = astra_model::document::Platform::current().filter_core_options(&mut table);
    let warning = if ignored.is_empty() {
        None
    } else {
        Some(format!(
            "Ignoring unsupported configuration on {}: {}",
            std::env::consts::OS,
            ignored.join(", ")
        ))
    };
    Ok((table, warning))
}

pub fn manager(source: &str) -> Result<Cow<'_, str>> {
    migrate(source, Kind::Manager)
}

#[derive(Clone, Copy)]
enum Kind {
    Core,
    Manager,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Manager => "manager",
        }
    }

    fn legacy(self, table: &toml::Table) -> bool {
        let field = |section: &str, key: &str| {
            table
                .get(section)
                .and_then(|value| value.get(key))
                .is_some()
        };
        match self {
            Self::Core => {
                table.contains_key("subscription")
                    || ["auto_interface", "interface", "auto_gateway", "gateway", "gateway6"]
                        .iter()
                        .any(|key| field("tun", key))
            }
            Self::Manager => {
                ["role", "upstream", "web"]
                    .iter()
                    .any(|key| table.contains_key(*key))
                    || field("agent", "name")
                    || field("limits", "upload_bytes")
            }
        }
    }
}

fn fields(source: &str, description: &str) -> Result<toml::Table> {
    toml::from_str(source).map_err(|error: toml::de::Error| match error.span() {
        Some(span) => anyhow::anyhow!("{description} at bytes {}..{}", span.start, span.end),
        None => anyhow::anyhow!("{description}"),
    })
}

fn migrate(source: &str, kind: Kind) -> Result<Cow<'_, str>> {
    let table = fields(source, "invalid configuration TOML")?;
    migrate_table(source, kind, &table)
}

fn migrate_table<'a>(source: &'a str, kind: Kind, table: &toml::Table) -> Result<Cow<'a, str>> {
    if !kind.legacy(table) {
        return Ok(Cow::Borrowed(source));
    }
    ensure!(
        source.len() <= DOCUMENT_LIMIT,
        "legacy configuration exceeds 1 MiB"
    );
    let program = converter_path(&std::env::current_exe()?)?;
    let mut command = Command::new(&program);
    command.args(["migrate-config", "--kind", kind.name(), "--stdin"]);
    // Anonymous file handles work as stdin/stdout on all platforms. Concurrent
    // pipe draining is unnecessary, including for inputs larger than a pipe buffer.
    let mut input = tempfile::tempfile()?;
    input.write_all(source.as_bytes())?;
    input.rewind()?;
    let output = crate::command::output_with_input(
        &mut command,
        Duration::from_secs(30),
        input.into(),
        DOCUMENT_LIMIT as u64 + 1,
    )
    .with_context(|| format!("cannot run configuration converter {}", program.display()))?;
    ensure!(
        output.status.success(),
        "astra-convert {} migration failed ({}): {}",
        kind.name(),
        output.status,
        String::from_utf8_lossy(&output.stderr)
            .trim()
            .chars()
            .take(4096)
            .collect::<String>()
    );
    ensure!(
        output.stdout.len() <= DOCUMENT_LIMIT,
        "converted configuration exceeds 1 MiB"
    );
    let converted = String::from_utf8(output.stdout).context("converter returned invalid UTF-8")?;
    let result = fields(&converted, "converter returned invalid TOML")?;
    ensure!(
        !converted.trim().is_empty() && !kind.legacy(&result),
        "astra-convert did not produce a migrated configuration"
    );
    Ok(Cow::Owned(converted))
}

fn converter_path(caller: &Path) -> Result<PathBuf> {
    let dir = caller
        .parent()
        .context("executable has no parent directory")?;
    let name = crate::platform::executable("astra-convert");
    let adjacent = dir.join(&name);
    if adjacent.is_file() {
        return Ok(adjacent);
    }
    // Cargo test harnesses have a hash suffix, unlike packaged Astra binaries.
    // Recognize only the two layouts used by Cargo, never an arbitrary ancestor.
    if let Some(profile) = test_profile(caller) {
        return Ok(profile.join(name));
    }
    Ok(adjacent)
}

fn test_profile(caller: &Path) -> Option<&Path> {
    let (_, hash) = caller.file_stem()?.to_str()?.rsplit_once('-')?;
    if hash.len() != 16 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let dir = caller.parent()?;
    let profile = if dir.ends_with("deps") {
        dir.parent()?
    } else if dir.ends_with("out")
        && dir.parent()?.ends_with(hash)
        && dir.ancestors().nth(3)?.ends_with("build")
    {
        dir.ancestors().nth(4)?
    } else {
        return None;
    };
    (profile.ends_with("debug") || profile.ends_with("release")).then_some(profile)
}

#[cfg(test)]
#[path = "test/config_migration_test.rs"]
mod tests;
