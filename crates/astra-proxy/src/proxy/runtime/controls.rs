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
    let mut snapshot = app.metrics.snapshot();
    snapshot.mode = app.overrides.load().mode;
    snapshot.system_proxy = app.config.system_proxy.is_some();
    snapshot.tun = app.config.tun.is_some();
    snapshot.allow_lan = app.lan_enabled();
    snapshot.groups = app.groups.snapshot(&app);
    #[cfg(feature = "abandoned-hosted")]
    if let Some(host) = &app.hosted {
        host.merge_snapshot(&mut snapshot);
    }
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
        #[cfg(feature = "abandoned-hosted")]
        let mut worker_source = self
            .effective_text
            .as_deref()
            .map(toml::from_str::<toml::Table>)
            .transpose()?;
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
            #[cfg(feature = "abandoned-hosted")]
            if let Some(doc) = &mut worker_source {
                doc.entry("proxy_groups")
                    .or_insert_with(|| toml::Value::Table(Default::default()))
                    .as_table_mut()
                    .context("invalid proxy_groups")?
                    .insert(name.clone(), toml::Value::try_from(&*group)?);
            }
        }
        astra_model::groups::validate(
            &self.config.proxy_groups,
            &self.outbounds.keys().cloned().collect(),
        )
        .map_err(anyhow::Error::msg)?;
        self.groups = crate::proxy::groups::Groups::new(&self.config)?;
        #[cfg(feature = "abandoned-hosted")]
        {
            self.effective_text = worker_source.map(|doc| toml::to_string(&doc)).transpose()?;
        }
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
        #[cfg(feature = "abandoned-hosted")]
        {
            if let Some(host) = &self.hosted {
                host.ensure_consistent()?;
            }
            if !matches!(
                command,
                Command::Snapshot | Command::Disconnect(_) | Command::TestGroup(_)
            ) {
                if let Some(host) = &self.hosted {
                    anyhow::ensure!(
                        !host.busy().await,
                        "an update is prepared; retry changes after activation"
                    );
                }
            }
        }
        let app = self.current.load_full();
        let previous = (*app.overrides.load_full()).clone();
        let mut next = previous.clone();
        let mut reapply = false;
        let persist_overrides = !matches!(command, Command::SetChain { .. });
        let mut chains = None;
        let mut disconnect = None;
        match command {
            Command::Snapshot => return Ok(self.runtime_snapshot()),
            Command::Disconnect(id) => {
                #[cfg(feature = "abandoned-hosted")]
                if let Some(host) = &app.hosted {
                    anyhow::ensure!(host.disconnect(id).await?, "connection no longer exists");
                    return Ok(self.runtime_snapshot());
                }
                anyhow::ensure!(app.metrics.disconnect(id), "connection no longer exists");
                return Ok(self.runtime_snapshot());
            }
            Command::TestGroup(name) => {
                #[cfg(feature = "abandoned-hosted")]
                if let Some(host) = &app.hosted {
                    host.test_group(name).await?;
                    return Ok(self.runtime_snapshot());
                }
                crate::proxy::groups::Groups::request_test(app, name)?;
                return Ok(self.runtime_snapshot());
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
            }
            Command::Tun(enabled) => {
                next.tun = Some(enabled);
                reapply = true;
            }
            Command::Reset => {
                next = Overrides::default();
                chains = Some(Default::default());
                reapply = true;
            }
        }
        let candidate = if reapply {
            let path = self.path.clone();
            let text = self.text.clone();
            let mut candidate = tokio::task::spawn_blocking(move || {
                App::from_text(&path, text).map(|app| crate::subscription::cached_app(&path, app))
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
            #[cfg(feature = "abandoned-hosted")]
            if let Some(host) = &app.hosted {
                // A lost worker reply may follow a successful worker-side commit.
                // Never claim a rollback by restoring only the host's copy.
                host.overrides(next.clone(), disconnect.clone(), || {
                    let mut checkpoint = self.begin_override_checkpoint(&self.path, &next)?;
                    app.groups
                        .commit_overrides(&app, next, disconnect.as_deref());
                    checkpoint.commit();
                    Ok(())
                })
                .await?;
                return Ok(self.runtime_snapshot());
            }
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
