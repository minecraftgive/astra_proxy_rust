use super::*;
use astra_model::runtime::Command;
use astra_model::runtime::Overrides;
use astra_model::runtime::Snapshot;

pub(super) struct OverrideCheckpoint {
    path: PathBuf,
    previous: Option<Vec<u8>>,
    consistency: Arc<std::sync::OnceLock<String>>,
    committed: bool,
}
impl OverrideCheckpoint {
    fn begin(
        path: PathBuf,
        next: &Overrides,
        consistency: Arc<std::sync::OnceLock<String>>,
    ) -> Result<Self> {
        let previous = match astra_platform::storage::read_bounded(&path, 1024 * 1024) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        // Atomic replacement can succeed before its directory flush fails.
        // Arm rollback before attempting the write, including that error path.
        let checkpoint = Self {
            path,
            previous,
            consistency,
            committed: false,
        };
        astra_platform::storage::write_json(&checkpoint.path, next)?;
        Ok(checkpoint)
    }
    pub(super) fn commit(&mut self) {
        self.committed = true;
    }
}
impl Drop for OverrideCheckpoint {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let restored = match &self.previous {
            Some(bytes) => astra_platform::storage::atomic_write(
                &self.path,
                bytes,
                astra_platform::storage::WritePolicy::runtime(),
            ),
            None => match std::fs::remove_file(&self.path) {
                Ok(()) => self
                    .path
                    .parent()
                    .map_or(Ok(()), astra_platform::storage::sync_directory),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            },
        };
        if let Err(error) = restored {
            let message = format!(
                "Runtime override outcome unknown: restoring its checkpoint failed: {error}"
            );
            tracing::error!(%message);
            let _ = self.consistency.set(message);
        }
    }
}
pub(super) fn load(path: &std::path::Path) -> Result<Overrides> {
    Ok(astra_platform::runtime::load_overrides(path)?)
}

pub(super) fn snapshot(current: &Current) -> Snapshot {
    let app = current.load_full();
    app_snapshot(&app)
}

pub(super) fn app_snapshot(app: &App) -> Snapshot {
    scoped_snapshot(app, true, true)
}

pub(super) fn scoped_snapshot(app: &App, connections: bool, groups: bool) -> Snapshot {
    let mut snapshot = app.metrics.sample(connections);
    snapshot.mode = app.overrides.load().mode;
    snapshot.system_proxy = app.config.system_proxy.is_some();
    snapshot.tun = app.config.tun.is_some();
    snapshot.allow_lan = app.lan_enabled();
    if !groups {
        return snapshot;
    }
    snapshot.groups = app.groups.snapshot(&app);
    snapshot.truncated |= snapshot.groups.len() < app.config.proxy_groups.len()
        || snapshot
            .groups
            .iter()
            .any(|g| g.members.len() < app.config.proxy_groups[&g.name].members.len());
    snapshot
}

impl App {
    /// Called only on a fresh, unpublished candidate, before acquiring OS resources.
    pub(super) fn apply_runtime_chains(
        &mut self,
        chains: std::collections::BTreeMap<String, Vec<String>>,
    ) -> Result<()> {
        if chains.is_empty() {
            return Ok(());
        }
        for (name, members) in &chains {
            let group = self
                .config
                .proxy_groups
                .get_mut(name)
                .with_context(|| format!("unknown proxy group {name}"))?;
            anyhow::ensure!(
                !astra_model::groups::builtin(name) && group.subscription.is_none(),
                "choose a regular proxy group for the chain; subscription groups can be hops"
            );
            group.mode = astra_model::groups::Mode::Relay;
            group.members = members.clone();
            group.selected = None;
            group.include_all = false;
            group.include_all_groups = false;
            group.filter = None;
            group.exclude_filter = None;
        }
        astra_model::groups::validate(
            &self.config.proxy_groups,
            &self.outbounds.keys().cloned().collect(),
        )
        .map_err(anyhow::Error::msg)?;
        self.groups = crate::proxy::groups::Groups::new(&self.config)?;
        self.runtime_chains = chains;
        Ok(())
    }
}

impl State {
    pub(super) fn begin_override_checkpoint(
        &self,
        source: &std::path::Path,
        next: &Overrides,
    ) -> Result<OverrideCheckpoint> {
        let path = astra_platform::storage::runtime_path(source, "overrides")?;
        let mut value = next.clone();
        // Keep the existing elevated-start policy: a later unprivileged launch
        // must not silently inherit this process's privileged TUN session.
        if self.elevated_tun {
            value.tun = None;
        }
        OverrideCheckpoint::begin(path, &value, self.consistency.clone())
    }

    pub(super) fn runtime_snapshot(&self) -> Snapshot {
        snapshot(&self.current)
    }

    pub(super) async fn runtime_control(&mut self, command: Command) -> Result<Snapshot> {
        if let Some(error) = self.consistency.get() {
            anyhow::bail!("{error}");
        }
        let app = self.current.load_full();
        let previous = (*app.overrides.load_full()).clone();
        let mut next = previous.clone();
        let mut reapply = false;
        let mut mode_switch = false;
        let persist_overrides = !matches!(command, Command::SetChain { .. });
        let mut chains = None;
        let mut disconnect = None;
        match command {
            Command::Snapshot => return Ok(self.runtime_snapshot()),
            Command::Disconnect(id) => {
                anyhow::ensure!(app.metrics.disconnect(id), "connection no longer exists");
                return Ok(self.runtime_snapshot());
            }
            Command::TestGroup(name) => {
                app.groups.test_group(&app, &name).await?;
                return Ok(self.runtime_snapshot());
            }
            Command::TestNode { group, node } => {
                app.groups.test_node(&app, group.as_deref(), &node).await?;
                return Ok(self.runtime_snapshot());
            }
            Command::SelectFastest { group } => {
                let config = app
                    .config
                    .proxy_groups
                    .get(&group)
                    .context("unknown proxy group")?;
                anyhow::ensure!(
                    config.mode == astra_model::groups::Mode::Select,
                    "only select groups accept manual choices"
                );
                app.groups.test_group(&app, &group).await?;
                let fastest = app.groups.fastest_member(&group)?;
                let current = previous
                    .selected
                    .get(&group)
                    .or(config.selected.as_ref())
                    .or_else(|| config.members.first());
                if config.disconnect_on_manual && current != Some(&fastest) {
                    disconnect = Some(group.clone());
                }
                next.selected.insert(group, fastest);
            }
            Command::SetMode(mode) => next.mode = mode,
            Command::AllowLan(enabled) => {
                if enabled {
                    anyhow::ensure!(app.config.socks5_listen.iter().chain(&app.config.http_listen).chain(&app.config.mixed_listen).any(|s| s.parse::<std::net::SocketAddr>().is_ok_and(|a| !a.ip().is_loopback())), "configure a non-loopback listener such as 0.0.0.0:7890 before enabling LAN access");
                }
                next.allow_lan = Some(enabled);
            }
            Command::Select { group, member } => {
                let config = app
                    .config
                    .proxy_groups
                    .get(&group)
                    .context("unknown proxy group")?;
                anyhow::ensure!(
                    config.mode == astra_model::groups::Mode::Select,
                    "only select groups accept manual choices"
                );
                anyhow::ensure!(
                    astra_model::groups::member_path(&app.config.proxy_groups, &group, &member)
                        .is_some(),
                    "node is not a reachable group member"
                );
                let current = previous
                    .selected
                    .get(&group)
                    .or(config.selected.as_ref())
                    .or_else(|| config.members.first());
                if config.disconnect_on_manual && current != Some(&member) {
                    disconnect = Some(group.clone());
                }
                next.selected.insert(group, member);
            }
            Command::SetChain { group, members } => {
                let mut updated = app.runtime_chains.clone();
                if let Some(members) = members {
                    anyhow::ensure!(
                        (1..=astra_model::chain::MAX_HOPS).contains(&members.len()),
                        "a runtime chain requires 1..=32 ordered members"
                    );
                    if updated.get(&group) == Some(&members) {
                        return Ok(self.runtime_snapshot());
                    }
                    updated.insert(group, members);
                } else if updated.remove(&group).is_none() {
                    anyhow::ensure!(
                        app.config.proxy_groups.contains_key(&group),
                        "unknown proxy group {group}"
                    );
                    return Ok(self.runtime_snapshot());
                }
                chains = Some(updated);
                reapply = true;
            }
            Command::SystemProxy(enabled) => {
                next.system_proxy = Some(enabled);
                reapply = true;
                mode_switch = true;
            }
            Command::Tun(enabled) => {
                next.tun = Some(enabled);
                reapply = true;
                mode_switch = true;
            }
            Command::SetModes { system_proxy, tun } => {
                if let Some(v) = system_proxy {
                    next.system_proxy = Some(v);
                }
                if let Some(v) = tun {
                    next.tun = Some(v);
                }
                reapply = true;
                mode_switch = true;
            }
            Command::Reset => {
                next = Overrides::default();
                chains = Some(Default::default());
                reapply = true;
            }
        }
        let candidate = if mode_switch {
            Some(app.clone_for_mode_switch(&next)?)
        } else if reapply {
            let path = self.path.clone();
            let text = self.text.clone();
            let node_files = self.node_files.clone();
            let routing_text = (!self.routing_text.is_empty()).then(|| self.routing_text.clone());
            let previous = app.subscription_cache.clone();
            let mut candidate = tokio::task::spawn_blocking(move || {
                App::from_bundle(
                    &path,
                    text,
                    crate::NodeOverrides::Snapshots(node_files),
                    crate::RoutingOverride::Text(routing_text),
                    None,
                )
                .map(|app| crate::subscription::restore_app(&path, app, previous))
            })
            .await??;
            candidate.apply_runtime_modes(&next)?;
            if candidate.config.system_proxy.is_some() {
                crate::mode_config::system_proxy_address(&candidate.config)?;
            }
            Some(candidate)
        } else {
            None
        };
        if let Some(candidate) = candidate {
            // Candidate preparation owns its overrides. Cancellation before the
            // final synchronous commit cannot change current routing or disk.
            self.apply_overrides(
                self.path.clone(),
                candidate,
                persist_overrides.then_some(next),
                chains,
            )
            .await?;
        } else {
            let mut checkpoint = self.begin_override_checkpoint(&self.path, &next)?;
            app.groups
                .commit_overrides(&app, next, disconnect.as_deref());
            checkpoint.commit();
        }
        Ok(self.runtime_snapshot())
    }
}

#[cfg(test)]
#[path = "../../test/proxy_runtime_controls_test.rs"]
mod tests;
