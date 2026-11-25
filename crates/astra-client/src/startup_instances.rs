//! Shared startup pass for terminal and desktop frontends.
use crate::protocol::*;
use anyhow::{Context, Result};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
};

pub fn stopped(row: &Row) -> bool {
    row.pid.is_none() && (row.state == "Stopped" || row.state.starts_with("Stopped ("))
}

pub fn selected(row: &Row, details: &HashMap<String, InstanceDetails>) -> bool {
    stopped(row)
        && details
            .get(&row.instance.name)
            .is_some_and(|detail| detail.auto_start && !detail.config_unavailable)
}

pub fn candidates(rows: &[Row], details: &HashMap<String, InstanceDetails>) -> VecDeque<String> {
    rows.iter()
        .filter(|row| selected(row, details))
        .map(|row| row.instance.name.clone())
        .collect()
}

/// A file-backed record for launches that have no terminal to display errors.
pub fn log_startup(home: &std::path::Path, message: &str) -> Result<()> {
    use astra_platform::platform::OpenOptionsExt;
    use std::io::Write;
    astra_platform::storage::private_dir(home)
        .with_context(|| format!("Prepare startup log directory {}", home.display()))?;
    let path = home.join("startup.log");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("Open startup log {}", path.display()))?;
    let message: String = message
        .chars()
        .filter(|c| !c.is_control())
        .take(4096)
        .collect();
    writeln!(file, "[{}] {message}", chrono::Local::now().to_rfc3339())?;
    file.sync_data()?;
    Ok(())
}

/// Headless launch: never restore a UI session, enter raw mode or create a
/// missing configuration. The manager retains validation and rollback policy.
/// The same path is used by Windows sign-in, macOS launchd and Linux systemd;
/// failures are logged instead of opening a terminal or requesting elevation.
pub async fn run_silent(socket: PathBuf, context: crate::windows::Context) -> Result<()> {
    anyhow::ensure!(!astra_ipc::management::maintenance::pending(&context.home)?, "Unfinished maintenance requires the recovery interface; business instances were not started");
    log_startup(&context.home, "Silent startup started")?;
    let result: Result<()> = async {
        let initial = instances(&socket)
            .await
            .context("Read instances for silent startup")?;
        let details = initial.details.unwrap_or_default();
        let mut names = candidates(&initial.rows, &details);
        if names.is_empty() {
            log_startup(
                &context.home,
                "No stopped instances have auto_start enabled",
            )?;
        }
        let mut failures = Vec::new();
        while !names.is_empty() {
            // Always recheck current state in case an instance started independently.
            let current = instances(&socket)
                .await
                .context("Refresh instances for silent startup")?;
            let details = current.details.unwrap_or_default();
            let name = names.pop_front().unwrap();
            let selected = current
                .rows
                .iter()
                .find(|row| row.instance.name == name && selected(row, &details));
            let Some(row) = selected else {
                log_startup(
                    &context.home,
                    &format!(
                        "Skipped {name}: no longer stopped, registered or enabled for auto_start"
                    ),
                )?;
                continue;
            };
            let _ = row;
            log_startup(&context.home, &format!("Starting {name}"))?;
            // This dedicated request fails closed against older managers and
            // atomically rejects interactive elevation across the whole plan.
            // Do not fall back to Start, ForceStart or PrepareConfig here.
            match execute(
                &socket,
                v2::Command::StartSilent {
                    instance: name.clone(),
                },
            )
            .await
            {
                Ok(_) => log_startup(&context.home, &format!("Started {name}"))?,
                Err(error) => {
                    let failure = format!("{name}: {error:#}");
                    log_startup(&context.home, &format!("Failed {failure}"))?;
                    failures.push(failure);
                }
            }
        }
        anyhow::ensure!(
            failures.is_empty(),
            "Silent startup failed: {}",
            failures.join("; ")
        );
        log_startup(&context.home, "Silent startup completed")?;
        Ok(())
    }
    .await;
    if let Err(error) = &result {
        log_startup(&context.home, &format!("Silent startup error: {error:#}"))?;
    }
    result
}
