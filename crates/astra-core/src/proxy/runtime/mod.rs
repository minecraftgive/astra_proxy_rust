mod controls;
use crate::{inbound, system_proxy, transparent, App};
use anyhow::{Context, Result};
use arc_swap::ArcSwap;
use astra_model::Inbound;
use astra_platform::supervision::Task;
use inbound::accept;
use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::Mutex};

pub type Current = Arc<ArcSwap<App>>;
#[derive(Clone, Hash, PartialEq, Eq)]
struct Key(Inbound, String);
struct Listener {
    task: Task,
    socket: Arc<TcpListener>,
}
struct GroupWorker(Task);
impl Drop for GroupWorker {
    fn drop(&mut self) {
        self.0.abort();
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}
pub struct State {
    consistency: Arc<std::sync::OnceLock<String>>,
    generation: u64,
    generation_counter: Arc<std::sync::atomic::AtomicU64>,
    path: PathBuf,
    text: String,
    node_files: Vec<astra_model::control::ConfigFileSnapshot>,
    routing_text: String,
    current: Current,
    listeners: HashMap<Key, Listener>,
    takeover: inbound::takeover::Takeover,
    dns: Option<crate::dns::Guard>,
    system: system_proxy::Guard,
    system_journal: PathBuf,
    group_worker: Option<GroupWorker>,
    outbound_interface: Option<meow_common::outbound_iface::OutboundIfaceGuard>,
    elevated_tun: bool,
}
impl State {
    async fn task_failure(&mut self) -> Option<String> {
        if let Some(error) = self.consistency.get() {
            return Some(error.clone());
        }
        for listener in self.listeners.values_mut() {
            if let Some(error) = listener.task.check().await {
                return Some(error);
            }
        }
        if let Some(worker) = &mut self.group_worker {
            if let Some(error) = worker.0.check().await {
                return Some(error);
            }
        }
        if let Some(dns) = &mut self.dns {
            if let Some(error) = dns.failure().await {
                return Some(error);
            }
        }
        self.takeover.failure().await
    }
    async fn refresh_egress(
        &mut self,
        pending: &mut Option<astra_model::config::proxy::EgressConfig>,
    ) -> Result<bool> {
        let app = self.current.load_full();
        let tun = app.config.tun.clone();
        if !app.config.egress.needs_discovery(tun.is_some()) {
            *pending = None;
            return Ok(false);
        }
        let mut observed = app.config.egress.clone();
        let previous = observed.clone();
        let (observed, direct_routes) = tokio::task::spawn_blocking(move || {
            let routes = crate::egress::prepare_egress(&mut observed, tun.as_ref())?;
            Ok::<_, anyhow::Error>((observed, routes))
        })
        .await??;
        app.direct_routes.store(Arc::new(direct_routes));
        if !crate::egress::settled_update(&previous, observed.clone(), pending) {
            return Ok(false);
        }
        let tun_enabled = app.config.tun.is_some();
        let iface_changed = previous.effective_interface(tun_enabled)
            != observed.effective_interface(tun_enabled);
        let bypass_v4 = app
            .config
            .tun
            .as_ref()
            .is_some_and(|t| t.bypass.iter().any(|c| !c.contains(':')))
            && previous.effective_gateway4() != observed.effective_gateway4();
        let bypass_v6 = app
            .config
            .tun
            .as_ref()
            .is_some_and(|t| t.bypass.iter().any(|c| c.contains(':')))
            && previous.effective_gateway6() != observed.effective_gateway6();
        let path = self.path.clone();
        let text = self.text.clone();
        let node_files = self.node_files.clone();
        let routing_text = (!self.routing_text.is_empty()).then(|| self.routing_text.clone());
        let cache = app.subscription_cache.clone();
        let candidate = tokio::task::spawn_blocking(move || {
            App::from_bundle(
                &path,
                text,
                crate::NodeOverrides::Snapshots(node_files),
                crate::RoutingOverride::Text(routing_text),
                None,
            )
            .map(|app| crate::subscription::restore_app(&path, app, cache))
        })
        .await??;
        self.apply(self.path.clone(), candidate).await?;
        *pending = None;
        let updated = self.current.load();
        let _ = crate::egress::cache_egress(
            &self.path,
            &updated.config.egress,
            updated.config.tun.is_some(),
        );
        if iface_changed || bypass_v4 || bypass_v6 {
            tracing::info!(
                interface = ?updated.config.egress.effective_interface(updated.config.tun.is_some()),
                gateway = ?updated.config.egress.effective_gateway4(),
                gateway6 = ?updated.config.egress.effective_gateway6(),
                "physical egress changed; new connections use the updated interface"
            );
        } else {
            tracing::debug!(
                interface = ?updated.config.egress.effective_interface(updated.config.tun.is_some()),
                gateway = ?updated.config.egress.effective_gateway4(),
                gateway6 = ?updated.config.egress.effective_gateway6(),
                "egress gateway updated without dropping active sessions"
            );
        }
        Ok(true)
    }
    async fn apply(&mut self, path: PathBuf, candidate: App) -> Result<()> {
        self.apply_overrides(path, candidate, None, None).await
    }
    async fn apply_subscription(&mut self, path: PathBuf, candidate: Option<App>) -> Result<bool> {
        let Some(candidate) = candidate else {
            return Ok(false);
        };
        self.apply(path, candidate).await?;
        Ok(true)
    }
    async fn save_subscription_cache(&mut self) {
        let app = self.current.load_full();
        match crate::subscription::save_pending(&self.path, &app).await {
            Ok(true) => tracing::info!("subscription node cache saved"),
            Ok(false) => {}
            Err(error) => tracing::warn!(
                error = %astra_convert::subscription::diagnostics::error(&error),
                "subscription cache save failed; active nodes retained"
            ),
        }
    }
    async fn apply_overrides(
        &mut self,
        path: PathBuf,
        mut candidate: App,
        overrides: Option<astra_model::runtime::Overrides>,
        chains: Option<std::collections::BTreeMap<String, Vec<String>>>,
    ) -> Result<()> {
        if let Some(error) = self.consistency.get() {
            anyhow::bail!("{error}");
        }
        let override_checkpoint = overrides.clone();
        astra_ipc::progress::report("Prepare runtime", path.display().to_string());
        let old = self.current.load_full();
        let old_bindings = &old.config.process_bindings;
        let new_bindings = &candidate.config.process_bindings;
        let blocked = |binding: &crate::proxy::session::Binding| {
            matches!(binding, crate::proxy::session::Binding::Block)
        };
        anyhow::ensure!(
            old_bindings.len() == new_bindings.len()
                && old_bindings.iter().all(|(path, previous)| {
                    new_bindings
                        .get(path)
                        .is_some_and(|next| blocked(previous) == blocked(next))
                }),
            "adding, removing or blocking an application requires a core restart"
        );
        let chains = chains
            .or_else(|| (path == self.path).then(|| old.runtime_chains.clone()))
            .unwrap_or_default();
        candidate.apply_runtime_chains(chains)?;
        candidate.metrics = old.metrics.clone();
        candidate.overrides = if let Some(overrides) = overrides {
            Arc::new(ArcSwap::from_pointee(overrides))
        } else if self.generation > 0 && path != self.path {
            Arc::new(ArcSwap::from_pointee(controls::load(&path)?))
        } else {
            old.overrides.clone()
        };
        {
            let overrides = candidate.overrides.load_full();
            candidate.apply_runtime_modes(&overrides)?;
        }
        let legacy_journal = path.with_extension("system-proxy-state.toml");
        anyhow::ensure!(candidate.config.system_proxy.is_none() || legacy_journal==self.system_journal || !legacy_journal.exists(),
            "Legacy system proxy recovery record exists: {}. Stop the old core and run --restore-system-proxy before enabling",legacy_journal.display());
        if let (Some(candidate_dns), Some(old_dns)) = (&mut candidate.dns, &old.dns) {
            candidate_dns.inherit(old_dns)?;
        } else if old.dns.as_ref().is_some_and(|dns| dns.config.fake_ip) && candidate.dns.is_none()
        {
            anyhow::bail!("disabling active Fake IP requires a proxy restart");
        }
        let mut dns_addresses = candidate
            .dns
            .as_ref()
            .map(|dns| dns.config.listen.clone())
            .unwrap_or_default();
        if let Some(local) = crate::platform::system_dns::local_listener(&candidate.config) {
            if !dns_addresses.contains(&local) {
                dns_addresses.push(local);
            }
        }
        let replace_dns = self.dns.as_ref().map(|guard| &guard.addresses) != Some(&dns_addresses);
        let dns_prepared = if replace_dns && !dns_addresses.is_empty() {
            Some(
                crate::dns::Prepared::bind(&dns_addresses, self.dns.as_ref())
                    .await
                    .context("bind DNS UDP/TCP listeners")?,
            )
        } else {
            None
        };
        {
            let mut egress = candidate.config.egress.clone();
            let tun = candidate.config.tun.clone();
            let (egress, direct_routes) = tokio::task::spawn_blocking(move || {
                let routes = crate::egress::prepare_egress(&mut egress, tun.as_ref())?;
                Ok::<_, anyhow::Error>((egress, routes))
            })
            .await??;
            candidate.config.egress = egress;
            candidate.direct_routes.store(Arc::new(direct_routes));
        }
        crate::mode_config::validate(&candidate.config)?;
        let mut keys = vec![];
        if let Some(addr) = &candidate.config.socks5_listen {
            keys.push(Key(Inbound::Socks5, addr.clone()));
        }
        if let Some(addr) = &candidate.config.http_listen {
            keys.push(Key(Inbound::HttpConnect, addr.clone()));
        }
        if let Some(addr) = &candidate.config.mixed_listen {
            keys.push(Key(Inbound::Mixed, addr.clone()));
        }
        if let Some(settings) = &candidate.config.tproxy {
            keys.push(Key(Inbound::Tproxy, settings.listen.to_string()));
        }
        if let Some(settings) = &candidate.config.redirect {
            keys.push(Key(Inbound::Redirect, settings.listen.to_string()));
        }
        // All binds happen before committing. A failure drops only new resources.
        astra_ipc::progress::report(
            "Bind listeners",
            format!("{} requested TCP listeners", keys.len()),
        );
        let mut prepared = vec![];
        for key in &keys {
            if !self.listeners.contains_key(key) {
                let reusable = self
                    .listeners
                    .iter()
                    .find(|(old, _)| {
                        old.1 == key.1
                            && matches!(
                                old.0,
                                Inbound::Socks5 | Inbound::HttpConnect | Inbound::Mixed
                            )
                            && matches!(
                                key.0,
                                Inbound::Socks5 | Inbound::HttpConnect | Inbound::Mixed
                            )
                    })
                    .map(|(_, value)| value.socket.clone());
                let listener = if let Some(socket) = reusable {
                    socket
                } else {
                    Arc::new(if matches!(key.0, Inbound::Tproxy | Inbound::Redirect) {
                        transparent::tcp_listener(&key.1, key.0 == Inbound::Tproxy)?
                    } else {
                        TcpListener::bind(&key.1)
                            .await
                            .with_context(|| format!("bind listener {}", key.1))?
                    })
                };
                prepared.push((key.clone(), listener));
            }
        }
        astra_ipc::progress::report(
            "Prepare network modes",
            "Preparing TUN, DNS and system proxy resources",
        );
        let takeover = self
            .takeover
            .prepare(&candidate.config, &old.config)
            .await?;
        let system_listener_changed =
            crate::platform::system_listener_changed(&candidate.config, &old.config);
        let replace_system = candidate.config.system_proxy != old.config.system_proxy
            || (candidate.config.system_proxy.is_some()
                && (self.listeners.is_empty() || system_listener_changed));
        let text = candidate.source_text.clone();
        let node_files = candidate.node_file_snapshots();
        let routing_text = candidate.routing_text.clone();
        candidate.route_leases = takeover.route_leases(&old);
        // This is the last await before publishing live state.
        let mut override_checkpoint = override_checkpoint
            .as_ref()
            .map(|next| self.begin_override_checkpoint(&path, next))
            .transpose()?;
        // This is the default binding; a group can override it per connection.
        // A rejected reload drops the new
        // owner and restores the previous owner; old sessions keep their sockets.
        let (default_interface, _) = candidate.resolve_outbound_interface(None);
        let outbound_interface = default_interface
            .as_deref()
            .map(meow_common::outbound_iface::install_outbound_interface)
            .transpose()?;
        if replace_system {
            let mut system = std::mem::take(&mut self.system);
            let candidate_config = candidate.config.clone();
            let old_config = old.config.clone();
            let journal = self.system_journal.clone();
            let consistency = self.consistency.clone();
            let result = tokio::task::spawn_blocking(move || {
                let outcome = inbound::takeover::switch_system_proxy(
                    &mut system,
                    &candidate_config,
                    &old_config,
                    &journal,
                    &consistency,
                );
                (system, outcome)
            })
            .await;
            match result {
                Ok((system, outcome)) => {
                    self.system = system;
                    outcome?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        candidate.permits = old.permits.clone();
        candidate.udp_permits = old.udp_permits.clone();
        candidate.permits.resize(candidate.config.max_connections);
        candidate.udp_permits.resize(candidate.config.max_udp_flows);
        // Prepare first; disconnect sessions only once the entire reload can commit.
        astra_ipc::progress::report(
            "Commit runtime",
            "Resources ready; switching the active generation",
        );
        self.group_worker.take();
        {
            let routing = &mut *candidate;
            routing.groups.inherit(&old, &routing.config);
        }
        candidate.groups.committed(&old, &candidate.config);
        candidate.rules.inherit_revision(&old.rules);
        if let Some(revision) = candidate.rules.revision() {
            astra_model::observe::gauge!("rule.revision", "当前规则版本", "count").set(revision);
        }
        let effective_iface = |app: &App| -> Option<String> {
            app.config
                .egress
                .effective_interface(app.config.tun.is_some())
                .map(str::to_owned)
        };
        let bypass_gateways = |app: &App| -> (Option<std::net::Ipv4Addr>, Option<std::net::Ipv6Addr>) {
            let Some(tun) = &app.config.tun else {
                return (None, None);
            };
            let v4 = tun
                .bypass
                .iter()
                .any(|c| !c.contains(':'))
                .then(|| app.config.egress.effective_gateway4())
                .flatten();
            let v6 = tun
                .bypass
                .iter()
                .any(|c| c.contains(':'))
                .then(|| app.config.egress.effective_gateway6())
                .flatten();
            (v4, v6)
        };
        if old.config.tun.is_some() == candidate.config.tun.is_some()
            && effective_iface(&candidate) == effective_iface(&old)
            && bypass_gateways(&candidate) == bypass_gateways(&old)
        {
            candidate.egress_signal = old.egress_signal.clone();
        } else {
            old.egress_signal.send_replace(true);
        }
        let candidate = Arc::new(candidate);
        self.current.store(candidate);
        self.outbound_interface = outbound_interface;
        self.commit_prepared(
            path,
            text,
            node_files,
            routing_text,
            replace_dns,
            dns_prepared,
            keys,
            prepared,
            takeover,
        )
        .await;
        if let Some(checkpoint) = &mut override_checkpoint {
            checkpoint.commit();
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn commit_prepared(
        &mut self,
        path: PathBuf,
        text: String,
        node_files: Vec<astra_model::control::ConfigFileSnapshot>,
        routing_text: String,
        replace_dns: bool,
        dns_prepared: Option<crate::dns::Prepared>,
        keys: Vec<Key>,
        prepared: Vec<(Key, Arc<TcpListener>)>,
        takeover: inbound::takeover::Prepared,
    ) {
        if replace_dns {
            self.dns = dns_prepared.map(|prepared| prepared.start(self.current.clone()));
        }
        self.group_worker.take();
        if self.current.load().config.proxy_groups.values().any(|g| {
            matches!(
                g.mode,
                astra_model::groups::Mode::Auto
                    | astra_model::groups::Mode::Fallback
                    | astra_model::groups::Mode::LoadBalance
            )
        }) {
            let app = self.current.load_full();
            self.group_worker = Some(GroupWorker(Task::spawn(
                "proxy group refresh",
                async move {
                    loop {
                        app.groups.refresh_all(&app).await;
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                },
            )));
        }
        for (key, listener) in prepared {
            let task = Task::spawn_result(
                format!("{:?} TCP listener {}", key.0, key.1),
                accept(listener.clone(), key.0, self.current.clone()),
            );
            self.listeners.insert(
                key,
                Listener {
                    task,
                    socket: listener,
                },
            );
        }
        self.listeners.retain(|key, _| keys.contains(key));
        self.takeover.activate(takeover, &self.current).await;
        {
            let active = self.current.load();
            let cache_path = path.clone();
            let cache_egress = active.config.egress.clone();
            let cache_tun = active.config.tun.is_some();
            tokio::task::spawn_blocking(move || {
                if let Err(error) =
                    crate::egress::cache_egress(&cache_path, &cache_egress, cache_tun)
                {
                    tracing::warn!(%error, "could not save diagnostic egress cache");
                }
            });
        }
        self.path = path;
        self.text = text;
        self.node_files = node_files;
        self.routing_text = routing_text;
        self.generation = self.generation.wrapping_add(1);
        self.generation_counter
            .store(self.generation, std::sync::atomic::Ordering::Release);
        astra_ipc::control::applied_bundle(
            &self.path,
            &self.text,
            &self.node_files,
            (!self.routing_text.is_empty()).then_some(self.routing_text.as_str()),
        );
        tracing::info!(config=%self.path.display(), "configuration committed; existing sessions retain their generation");
    }

    async fn init_and_apply(
        path: PathBuf,
        mut candidate: App,
        system_journal: PathBuf,
        generation_counter: Arc<std::sync::atomic::AtomicU64>,
        elevated_tun: bool,
        resolver_slot: &std::sync::OnceLock<std::sync::Weak<ArcSwap<App>>>,
    ) -> Result<Self> {
        astra_ipc::progress::report("Prepare runtime", path.display().to_string());
        let legacy_journal = path.with_extension("system-proxy-state.toml");
        anyhow::ensure!(
            candidate.config.system_proxy.is_none()
                || legacy_journal == system_journal
                || !legacy_journal.exists(),
            "Legacy system proxy recovery record exists: {}. Stop the old core and run --restore-system-proxy before enabling",
            legacy_journal.display()
        );
        let mut dns_addresses = candidate
            .dns
            .as_ref()
            .map(|dns| dns.config.listen.clone())
            .unwrap_or_default();
        if let Some(local) = crate::platform::system_dns::local_listener(&candidate.config) {
            if !dns_addresses.contains(&local) {
                dns_addresses.push(local);
            }
        }
        let dns_prepared = if !dns_addresses.is_empty() {
            Some(
                crate::dns::Prepared::bind(&dns_addresses, None)
                    .await
                    .context("bind DNS UDP/TCP listeners")?,
            )
        } else {
            None
        };
        {
            let mut egress = candidate.config.egress.clone();
            let tun = candidate.config.tun.clone();
            let (egress, direct_routes) = tokio::task::spawn_blocking(move || {
                let routes = crate::egress::prepare_egress(&mut egress, tun.as_ref())?;
                Ok::<_, anyhow::Error>((egress, routes))
            })
            .await??;
            candidate.config.egress = egress;
            candidate.direct_routes.store(Arc::new(direct_routes));
        }
        crate::mode_config::validate(&candidate.config)?;
        let mut keys = vec![];
        if let Some(addr) = &candidate.config.socks5_listen {
            keys.push(Key(Inbound::Socks5, addr.clone()));
        }
        if let Some(addr) = &candidate.config.http_listen {
            keys.push(Key(Inbound::HttpConnect, addr.clone()));
        }
        if let Some(addr) = &candidate.config.mixed_listen {
            keys.push(Key(Inbound::Mixed, addr.clone()));
        }
        if let Some(settings) = &candidate.config.tproxy {
            keys.push(Key(Inbound::Tproxy, settings.listen.to_string()));
        }
        if let Some(settings) = &candidate.config.redirect {
            keys.push(Key(Inbound::Redirect, settings.listen.to_string()));
        }
        astra_ipc::progress::report(
            "Bind listeners",
            format!("{} requested TCP listeners", keys.len()),
        );
        let mut prepared = vec![];
        for key in &keys {
            let listener = Arc::new(if matches!(key.0, Inbound::Tproxy | Inbound::Redirect) {
                transparent::tcp_listener(&key.1, key.0 == Inbound::Tproxy)?
            } else {
                TcpListener::bind(&key.1)
                    .await
                    .with_context(|| format!("bind listener {}", key.1))?
            });
            prepared.push((key.clone(), listener));
        }
        astra_ipc::progress::report(
            "Prepare network modes",
            "Preparing TUN, DNS and system proxy resources",
        );
        let takeover = inbound::takeover::Takeover::default();
        let prepared_takeover = takeover
            .prepare(&candidate.config, &candidate.config)
            .await?;
        let replace_system = candidate.config.system_proxy.is_some();
        let text = candidate.source_text.clone();
        let node_files = candidate.node_file_snapshots();
        let routing_text = candidate.routing_text.clone();
        let leases = prepared_takeover.route_leases(&candidate);
        candidate.route_leases = leases;
        let (default_interface, _) = candidate.resolve_outbound_interface(None);
        let outbound_interface = default_interface
            .as_deref()
            .map(meow_common::outbound_iface::install_outbound_interface)
            .transpose()?;
        let consistency: Arc<std::sync::OnceLock<String>> = Default::default();
        let mut system = Default::default();
        if replace_system {
            let candidate_config = candidate.config.clone();
            let old_config = candidate.config.clone();
            let journal = system_journal.clone();
            let consistency = consistency.clone();
            let result = tokio::task::spawn_blocking(move || {
                let outcome = inbound::takeover::switch_system_proxy(
                    &mut system,
                    &candidate_config,
                    &old_config,
                    &journal,
                    &consistency,
                );
                (system, outcome)
            })
            .await;
            match result {
                Ok((next_system, outcome)) => {
                    system = next_system;
                    outcome?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        astra_ipc::progress::report(
            "Commit runtime",
            "Resources ready; switching the active generation",
        );
        if let Some(revision) = candidate.rules.revision() {
            astra_model::observe::gauge!("rule.revision", "当前规则版本", "count").set(revision);
        }
        let current = Arc::new(ArcSwap::from_pointee(candidate));
        let _ = resolver_slot.set(Arc::downgrade(&current));
        let mut state = Self {
            consistency,
            generation: 0,
            generation_counter,
            system_journal,
            text: String::new(),
            node_files: Vec::new(),
            routing_text: String::new(),
            path: path.clone(),
            current,
            listeners: HashMap::new(),
            group_worker: None,
            outbound_interface,
            elevated_tun,
            takeover,
            dns: None,
            system,
        };
        state
            .commit_prepared(
                path,
                text,
                node_files,
                routing_text,
                true,
                dns_prepared,
                keys,
                prepared,
                prepared_takeover,
            )
            .await;
        Ok(state)
    }
    async fn reload(&mut self, path: Option<PathBuf>) -> Result<()> {
        let elevated_uid = crate::platform::privilege::elevated_owner_uid()?;
        self.reload_with_owner(path, elevated_uid).await
    }
    async fn reload_with_owner(
        &mut self,
        path: Option<PathBuf>,
        elevated_uid: Option<u32>,
    ) -> Result<()> {
        let raw_path = path.unwrap_or_else(|| self.path.clone());
        let load_path = if elevated_uid.is_some() {
            anyhow::ensure!(
                raw_path.is_absolute(),
                "elevated reload requires an absolute configuration path"
            );
            raw_path
        } else {
            std::fs::canonicalize(raw_path)?
        };
        astra_ipc::progress::report("Read configuration", load_path.display().to_string());
        let same_profile = std::fs::canonicalize(&load_path).unwrap_or_else(|_| load_path.clone())
            == self.path
            || load_path == self.path;
        let previous = self.current.load().subscription_cache.clone();
        let (final_path, app) = tokio::task::spawn_blocking(move || -> Result<(PathBuf, App)> {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let app = if let Some(uid) = elevated_uid {
                crate::platform::unix_elevated::load_elevated_app(&load_path, uid, None)?
            } else {
                App::load(&load_path)?
            };
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let app = {
                let _ = elevated_uid;
                App::load(&load_path)?
            };
            let final_path = std::fs::canonicalize(&load_path)?;
            let app = if same_profile {
                crate::subscription::restore_app(&final_path, app, previous)
            } else {
                crate::subscription::cached_app(&final_path, app)
            };
            Ok((final_path, app))
        })
        .await??;
        self.apply(final_path, app).await?;
        self.save_subscription_cache().await;
        Ok(())
    }
}
pub async fn run(path: PathBuf, app: App) -> Result<()> {
    run_inner(path, app, None).await
}

/// An elevated core is stopped through its lifeline to the unprivileged
/// manager. A committed core survives loss of the manager connection; only
/// an authenticated explicit shutdown request fires this stop receiver.
pub async fn run_with_lifeline(
    path: PathBuf,
    app: App,
    stop: tokio::sync::oneshot::Receiver<()>,
) -> Result<()> {
    run_inner(path, app, Some(stop)).await
}

async fn lifeline_closed(lifeline: &mut Option<tokio::sync::oneshot::Receiver<()>>) {
    match lifeline {
        Some(stop) => {
            if stop.await.is_err() {
                // The committed core keeps serving when its manager detaches.
                *lifeline = None;
                std::future::pending::<()>().await;
            }
        }
        None => std::future::pending().await,
    }
}

async fn run_inner(
    path: PathBuf,
    app: App,
    mut lifeline: Option<tokio::sync::oneshot::Receiver<()>>,
) -> Result<()> {
    crate::platform::file_limit::prepare();
    crate::platform::network_recovery::set_profile(&path);
    crate::platform::network_recovery::set_enabled(app.config.experimental.network_recovery);
    // Claim management ownership before preparing any OS takeover resources.
    let control = astra_ipc::control::Control::from_env()?;
    crate::platform::network_recovery::recover_abandoned()
        .context("recover previous network settings before startup")?;
    let system_journal = if let Some(socket) = std::env::var_os("ASTRA_CONTROL_SOCKET") {
        PathBuf::from(socket).with_extension("system-proxy-state.toml")
    } else {
        astra_platform::storage::runtime_path(&path, "system-proxy")?
    };
    astra_platform::storage::prepare_parent(&system_journal)?;
    let mut overrides = controls::load(&path)?;
    let elevated_tun = crate::ELEVATED_TUN.swap(false, std::sync::atomic::Ordering::SeqCst);
    if elevated_tun {
        overrides.tun = Some(true);
    }
    let mut app = tokio::task::spawn_blocking({
        let path = path.clone();
        move || crate::subscription::cached_app(&path, app)
    })
    .await?;
    app.overrides.store(Arc::new(overrides.clone()));
    app.apply_runtime_modes(&overrides)?;
    if app.config.system_proxy.is_some() {
        crate::mode_config::system_proxy_address(&app.config)?;
    }
    // Node hostnames resolved inside protocol adapters follow the current
    // generation's encrypted resolver instead of the system resolver.
    let mut capture_sessions = tokio::task::JoinSet::new();
    let process_capture = {
        let bindings = app.config.process_bindings.clone();
        crate::platform::ProcessCapture::open(&bindings).await?
    };
    let process_listener = crate::inbound::process::listener()?;
    let mut process_sessions = tokio::task::JoinSet::new();
    let resolver_slot: Arc<std::sync::OnceLock<std::sync::Weak<ArcSwap<App>>>> =
        Arc::new(std::sync::OnceLock::new());
    let hook_slot = resolver_slot.clone();
    let _resolver = crate::dns::HostResolverGuard::install(move || {
        hook_slot
            .get()
            .and_then(|weak| weak.upgrade())
            .map(|current| current.load_full())
    });
    let generation_counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut state = State::init_and_apply(
        path,
        app,
        system_journal,
        generation_counter.clone(),
        elevated_tun,
        &resolver_slot,
    )
    .await?;
    let current = state.current.clone();
    let capture_ingress = process_capture.serve(current.clone(), &mut capture_sessions);
    let process_ingress =
        crate::inbound::process::serve(process_listener, current.clone(), &mut process_sessions);
    state.save_subscription_cache().await;
    let state = Arc::new(Mutex::new(state));
    let refresh = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut subscription_worker = {
        let refresh = refresh.clone();
        let state = state.clone();
        Task::spawn("subscription refresh", async move {
            #[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
            enum SubKey {
                Node(PathBuf),
                Legacy(String),
            }
            let mut generation = 0;
            let mut requested = 0;
            let mut due: std::collections::BTreeMap<SubKey, tokio::time::Instant> =
                std::collections::BTreeMap::new();
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let (revision, path, app) = {
                    let state = state.lock().await;
                    if state.generation != generation {
                        generation = state.generation;
                        due.clear();
                    }
                    (
                        state.generation,
                        state.path.clone(),
                        state.current.load_full(),
                    )
                };
                let request = refresh.load(std::sync::atomic::Ordering::Relaxed);
                if request != requested {
                    due.clear();
                    requested = request;
                }
                let now = tokio::time::Instant::now();
                let next_node = app
                    .node_subscriptions
                    .iter()
                    .find(|sub| {
                        let key = SubKey::Node(sub.path.clone());
                        due.get(&key).is_none_or(|time| now >= *time)
                    })
                    .cloned();
                if let Some(node_sub) = next_node {
                    due.insert(
                        SubKey::Node(node_sub.path.clone()),
                        now + Duration::from_secs(node_sub.settings.interval),
                    );
                    let started = std::time::Instant::now();
                    let endpoint =
                        astra_convert::subscription::diagnostics::endpoint(&node_sub.settings.url);
                    let retry_secs = node_sub.settings.interval;
                    let previous_nodes = node_sub.settings.managed_nodes.len();
                    tracing::info!(
                        subscription = %node_sub.name,
                        %endpoint,
                        proxy = %node_sub.settings.proxy,
                        import_groups = node_sub.settings.import_groups,
                        previous_nodes,
                        retry_secs,
                        "subscription update started"
                    );
                    let result = crate::subscription::prepare_node_file_update(
                        &path,
                        app,
                        node_sub.path.clone(),
                        node_sub.name.clone(),
                        node_sub.settings,
                    )
                    .await;
                    let mut state = state.lock().await;
                    if state.generation != revision {
                        tracing::info!(
                            subscription = %node_sub.name,
                            %endpoint,
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            "subscription result discarded because configuration changed"
                        );
                        continue;
                    }
                    match result {
                        Ok(Some(prepared)) => {
                            let target_path = prepared.target_path.clone();
                            let expected_original = prepared.original_text.clone();
                            let updated_text = prepared.updated_text.clone();
                            let disk_check = tokio::task::spawn_blocking(move || {
                                let disk_text = crate::read_bounded_file(
                                    &target_path,
                                    astra_model::config::NODES_DOCUMENT_LIMIT,
                                    "node file",
                                )?;
                                if disk_text != expected_original {
                                    return Ok(false);
                                }
                                crate::subscription::write_node_file_atomically(
                                    &target_path,
                                    &updated_text,
                                )?;
                                Ok::<bool, anyhow::Error>(true)
                            })
                            .await
                            .map_err(anyhow::Error::from)
                            .and_then(|res| res);
                            match disk_check {
                                Ok(false) => {
                                    tracing::info!(
                                        subscription = %node_sub.name,
                                        %endpoint,
                                        elapsed_ms = started.elapsed().as_millis() as u64,
                                        "subscription result discarded because node file changed on disk"
                                    );
                                }
                                Ok(true) => {
                                    let managed_nodes = prepared.managed_nodes;
                                    let managed_groups = prepared.managed_groups;
                                    let rollback_path = prepared.target_path;
                                    let rollback_text = prepared.original_text;
                                    match state.apply_subscription(path, Some(prepared.app)).await {
                                        Ok(true) => {
                                            generation = state.generation;
                                            tracing::info!(
                                                subscription = %node_sub.name,
                                                %endpoint,
                                                previous_nodes,
                                                nodes = managed_nodes,
                                                groups = managed_groups,
                                                elapsed_ms = started.elapsed().as_millis() as u64,
                                                retry_secs,
                                                "subscription updated"
                                            );
                                        }
                                        Ok(false) => {}
                                        Err(error) => {
                                            let _ = tokio::task::spawn_blocking(move || {
                                                crate::subscription::write_node_file_atomically(
                                                    &rollback_path,
                                                    &rollback_text,
                                                )
                                            })
                                            .await;
                                            tracing::warn!(
                                                subscription = %node_sub.name,
                                                %endpoint,
                                                previous_nodes,
                                                elapsed_ms = started.elapsed().as_millis() as u64,
                                                retry_secs,
                                                error = %astra_convert::subscription::diagnostics::error(&error),
                                                "subscription apply failed; previous nodes retained"
                                            );
                                        }
                                    }
                                }
                                Err(error) => {
                                    tracing::warn!(
                                        subscription = %node_sub.name,
                                        %endpoint,
                                        previous_nodes,
                                        elapsed_ms = started.elapsed().as_millis() as u64,
                                        retry_secs,
                                        error = %astra_convert::subscription::diagnostics::error(&error),
                                        "subscription node file write failed; previous nodes retained"
                                    );
                                }
                            }
                        }
                        Ok(None) => {
                            tracing::info!(
                                subscription = %node_sub.name,
                                %endpoint,
                                elapsed_ms = started.elapsed().as_millis() as u64,
                                retry_secs,
                                "subscription unchanged"
                            );
                        }
                        Err(error) => tracing::warn!(
                            subscription = %node_sub.name,
                            %endpoint,
                            previous_nodes,
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            retry_secs,
                            error = %astra_convert::subscription::diagnostics::error(&error),
                            "subscription download or validation failed; previous nodes retained"
                        ),
                    }
                    continue;
                }
                let Some((source, settings)) = app
                    .config
                    .subscriptions
                    .iter()
                    .find(|(name, _)| {
                        let key = SubKey::Legacy((*name).clone());
                        due.get(&key).is_none_or(|time| now >= *time)
                    })
                    .map(|(name, settings)| (name.clone(), settings.clone()))
                else {
                    continue;
                };
                due.insert(
                    SubKey::Legacy(source.clone()),
                    now + Duration::from_secs(settings.interval),
                );
                let started = std::time::Instant::now();
                let endpoint = astra_convert::subscription::diagnostics::endpoint(&settings.url);
                let retry_secs = settings.interval;
                let previous_nodes = settings.managed_nodes.len();
                tracing::info!(
                    subscription = %source, %endpoint,
                    proxy = %settings.proxy, import_groups = settings.import_groups,
                    previous_nodes, retry_secs,
                    "subscription update started"
                );
                let result =
                    crate::subscription::prepare_update(&path, app, &source, settings).await;
                let mut state = state.lock().await;
                if state.generation != revision {
                    tracing::info!(subscription = %source, %endpoint,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "subscription result discarded because configuration changed");
                    continue;
                }
                match result {
                    Ok(candidate) => match state.apply_subscription(path, candidate).await {
                        Ok(true) => {
                            generation = state.generation;
                            let app = state.current.load_full();
                            let managed = &app.config.subscriptions[&source];
                            tracing::info!(
                                subscription = %source, %endpoint, previous_nodes,
                                nodes = managed.managed_nodes.len(), groups = managed.managed_groups.len(),
                                elapsed_ms = started.elapsed().as_millis() as u64, retry_secs,
                                "subscription updated"
                            );
                            state.save_subscription_cache().await;
                        }
                        Ok(false) => {
                            tracing::info!(subscription = %source, %endpoint,
                                    elapsed_ms = started.elapsed().as_millis() as u64, retry_secs,
                                    "subscription unchanged");
                            state.save_subscription_cache().await;
                        }
                        Err(error) => {
                            tracing::warn!(subscription = %source, %endpoint, previous_nodes,
                                elapsed_ms = started.elapsed().as_millis() as u64, retry_secs,
                                error = %astra_convert::subscription::diagnostics::error(&error),
                                "subscription apply failed; previous nodes retained")
                        }
                    },
                    Err(error) => tracing::warn!(
                        subscription = %source, %endpoint, previous_nodes,
                        elapsed_ms = started.elapsed().as_millis() as u64, retry_secs,
                        error = %astra_convert::subscription::diagnostics::error(&error),
                        "subscription download or validation failed; previous nodes retained"
                    ),
                }
            }
        })
    };
    let (failures, mut fatal) = tokio::sync::mpsc::channel(1);
    let mut watch = {
        let state = state.clone();
        Task::spawn("runtime watchdog", async move {
            let mut previous_failure: Option<WatchCandidate> = None;
            let mut previous_egress_failure = String::new();
            let mut pending_egress = None;
            let mut egress_tick = 0u8;
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let (active_app, resource_due, config_reloaded) = {
                    let mut state = state.lock().await;
                    if let Err(error) = crate::platform::network_recovery::healthy() {
                        let _ = failures
                            .send(format!("network recovery assistant failed: {error:#}"))
                            .await;
                        break;
                    }
                    if let Some(error) = state.task_failure().await {
                        let _ = failures.send(error).await;
                        break;
                    }
                    egress_tick = (egress_tick + 1) % 2;
                    if egress_tick == 0 {
                        match state.refresh_egress(&mut pending_egress).await {
                            Ok(_) => previous_egress_failure.clear(),
                            Err(error) => {
                                pending_egress = None;
                                let detail = format!("{error:#}");
                                if detail != previous_egress_failure {
                                    tracing::warn!(error=%detail,"egress refresh deferred; previous configuration retained, retrying when network recovers");
                                    previous_egress_failure = detail;
                                }
                            }
                        }
                    }
                    let mut reloaded = false;
                    if state.current.load().config.watch_config {
                        let watch_path = state.path.clone();
                        let candidate = tokio::task::spawn_blocking(move || {
                            read_watch_candidate(&watch_path)
                        })
                        .await
                        .ok()
                        .flatten();
                        if let Some(candidate) = candidate {
                            let core_changed = candidate.core_text != state.text;
                            let nodes_changed = match &candidate.nodes {
                                Ok(files) => files != &state.node_files,
                                Err(_) => true,
                            };
                            let current_routing = (!state.routing_text.is_empty())
                                .then(|| state.routing_text.as_str());
                            let routing_changed = match &candidate.routing {
                                Ok(Some(text)) => {
                                    candidate.needs_routing && Some(text.as_str()) != current_routing
                                }
                                Ok(None) => false,
                                Err(_) => true,
                            };
                            if core_changed || nodes_changed || routing_changed {
                                if previous_failure.as_ref() != Some(&candidate) {
                                    if let Err(error) = state.reload(None).await {
                                        previous_failure = Some(candidate);
                                        tracing::warn!(%error, "automatic reload rejected; current configuration retained");
                                    } else {
                                        previous_failure = None;
                                        reloaded = true;
                                    }
                                }
                            } else {
                                previous_failure = None;
                            }
                        }
                    }
                    let active_app = state.current.load_full();
                    let resource_due = if !reloaded && active_app.rules.is_ready() {
                        if let Some(watch) = &active_app.rules.resource_watch {
                            let mut watch = watch.lock().await;
                            let due = watch.due(active_app.config.watch_config);
                            if due {
                                watch.attempted();
                            }
                            due
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    (active_app, resource_due, reloaded)
                };
                if !config_reloaded && resource_due {
                    if let Some(routing) = active_app.routing_config.clone() {
                        let base = active_app.chain_base.clone();
                        let config_path = active_app
                            .rules
                            .embedded
                            .as_ref()
                            .map(|embedded| embedded.load().rules.path.clone())
                            .unwrap_or_else(|| base.clone());
                        let compiled = tokio::task::spawn_blocking(move || {
                            crate::routing::Rules::compile_resources(&config_path, &base, &routing)
                        })
                        .await;
                        match compiled {
                            Ok(Ok(rules)) => {
                                let current_app = state.lock().await.current.load_full();
                                if Arc::ptr_eq(&current_app, &active_app) {
                                    if let Ok(revision) = active_app.rules.commit_resources(rules) {
                                        tracing::info!(revision, "routing resources refreshed");
                                    }
                                }
                            }
                            Ok(Err(error)) => {
                                tracing::warn!(%error, "routing resource automatic reload rejected; active generation retained");
                            }
                            Err(error) => {
                                tracing::warn!(%error, "routing resource reload worker failed; active generation retained");
                            }
                        }
                    }
                }
            }
        })
    };
    let lookup_current = current.clone();
    let control = control.with_fake_ip_lookup(move |addresses| {
        let app = lookup_current.load_full();
        async move {
            addresses
                .into_iter()
                .map(|address| {
                    let domain = app
                        .dns
                        .as_ref()
                        .map(|dns| dns.lookup_fake(address))
                        .transpose()
                        .map_err(|error| format!("{error:#}"))?
                        .flatten();
                    Ok(astra_model::control::FakeIpMapping { address, domain })
                })
                .collect()
        }
    });
    let control = {
        let current = current.clone();
        let generation_counter = generation_counter.clone();
        let started = std::time::Instant::now();
        let sequence = Arc::new(std::sync::atomic::AtomicU64::new(0));
        control.with_topic_telemetry(move |mask| {
            use astra_model::control::topics::*;
            use astra_model::runtime::{
                Coverage, DnsResolverStatus, RuntimeTelemetry, RuntimeView,
            };
            let app = current.load_full();
            let generation = generation_counter.load(std::sync::atomic::Ordering::Acquire);
            let view = RuntimeView {
                snapshot: controls::scoped_snapshot(
                    &app,
                    mask & CONNECTIONS != 0,
                    mask & (GROUPS | OVERVIEW) != 0,
                ),
                telemetry: Some(RuntimeTelemetry {
                    host_boot_id: astra_platform::lifecycle::boot_id().into(),
                    active_generation: Some(generation),
                    sample_sequence: sequence
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        + 1,
                    sample_elapsed_ms: started.elapsed().as_millis() as u64,
                    coverage: Coverage::Complete,
                    dns: (mask & DNS != 0).then(|| {
                        Box::new(
                            app.dns
                                .as_ref()
                                .map(|dns| dns.query_log())
                                .unwrap_or_default(),
                        )
                    }),
                    top_hosts: if mask & OVERVIEW != 0 {
                        app.metrics.top_hosts()
                    } else {
                        Vec::new()
                    },
                    chains: (mask & (GROUPS | OVERVIEW | CONNECTIONS) != 0).then(|| {
                        Box::new(app.scoped_chains(
                            mask & CONNECTIONS != 0,
                            mask & (GROUPS | OVERVIEW) != 0,
                        ))
                    }),
                    dns_resolver: (mask & DNS != 0)
                        .then(|| Box::new(DnsResolverStatus::from_config(app.config.dns.as_ref()))),
                    egress: (mask & OVERVIEW != 0).then(|| {
                        Box::new(crate::egress::to_status(
                            &app.config.egress,
                            app.config.tun.is_some(),
                        ))
                    }),
                    ..Default::default()
                }),
            };
            async move { Ok(view) }
        })
    };
    let control = {
        let inspect_current = current.clone();
        control.with_inspect_connection(move |connection_id| {
            let app = inspect_current.load_full();
            async move { app.metrics.inspect_connection(connection_id, &app.rules) }
        })
    };
    let service = control.run_with_runtime(
        |path| {
            let state = state.clone();
            async move {
                state
                    .lock()
                    .await
                    .reload(path)
                    .await
                    .map_err(|e| format!("{e:#}"))
            }
        },
        || {
            let state = state.clone();
            async move {
                let state = state.lock().await;
                Ok(astra_model::control::ConfigSnapshot {
                    api_version: astra_ipc::API_VERSION,
                    pid: std::process::id(),
                    path: state.path.clone(),
                    text: state.text.clone(),
                    routing_text: (!state.routing_text.is_empty())
                        .then(|| state.routing_text.clone()),
                    node_files: state.node_files.clone(),
                })
            }
        },
        |request| {
            let current = current.clone();
            async move {
                let app = current.load_full();
                app.rules.wait_ready().await;
                app.rules.explain_route(request)
            }
        },
        || {
            let refresh = refresh.clone();
            let state = state.clone();
            async move {
                if !state.lock().await.current.load().has_subscriptions() {
                    return Err("No subscriptions configured".into());
                }
                refresh.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            }
        },
        |command| {
            let state = state.clone();
            let current = current.clone();
            async move {
                match command {
                    astra_model::runtime::Command::Snapshot => Ok(controls::snapshot(&current)),
                    astra_model::runtime::Command::TestGroup(name) => {
                        let app = current.load_full();
                        app.groups
                            .test_group(&app, &name)
                            .await
                            .map_err(|error| format!("{error:#}"))?;
                        Ok(controls::app_snapshot(&current.load_full()))
                    }
                    astra_model::runtime::Command::TestNode { group, node } => {
                        let app = current.load_full();
                        app.groups
                            .test_node(&app, group.as_deref(), &node)
                            .await
                            .map_err(|error| format!("{error:#}"))?;
                        Ok(controls::app_snapshot(&current.load_full()))
                    }
                    astra_model::runtime::Command::SelectFastest { group } => {
                        let app = current.load_full();
                        let config = app
                            .config
                            .proxy_groups
                            .get(&group)
                            .ok_or_else(|| "unknown proxy group".to_owned())?;
                        if config.mode != astra_model::groups::Mode::Select {
                            return Err("only select groups accept manual choices".into());
                        }
                        app.groups
                            .test_group(&app, &group)
                            .await
                            .map_err(|error| format!("{error:#}"))?;
                        let fastest = app
                            .groups
                            .fastest_member(&group)
                            .map_err(|error| format!("{error:#}"))?;
                        state
                            .lock()
                            .await
                            .runtime_control(astra_model::runtime::Command::Select {
                                group,
                                member: fastest,
                            })
                            .await
                            .map_err(|error| format!("{error:#}"))
                    }
                    other => state
                        .lock()
                        .await
                        .runtime_control(other)
                        .await
                        .map_err(|error| format!("{error:#}")),
                }
            }
        },
    );
    let result = tokio::select! {
        biased;
        reason = fatal.recv() => Err(std::io::Error::other(reason.unwrap_or_else(|| "runtime watchdog channel closed".into()))),
        result = service => result,
        result = process_ingress => result,
        result = capture_ingress => result,
        reason = watch.failure() => Err(std::io::Error::other(reason)),
        reason = subscription_worker.failure() => Err(std::io::Error::other(reason)),
        _ = lifeline_closed(&mut lifeline) => {
            tracing::info!("authenticated lifecycle stop requested");
            Ok(())
        }
    };
    watch.abort();
    subscription_worker.abort();
    let mut state = state.lock().await;
    state.listeners.clear();
    state.group_worker.take();
    state.current.load().groups.stop_test();
    let restore = state.system.restore();
    let app = current.load_full();
    // Keep existing TUN flows, DNS and bypass routes usable while draining.
    // The limits are shared with older generations and block new admissions.
    app.permits.resize(0);
    app.udp_permits.resize(0);
    if tokio::time::timeout(
        Duration::from_secs(app.config.shutdown_timeout_secs),
        async {
            tokio::join!(app.permits.idle(), app.udp_permits.idle());
        },
    )
    .await
    .is_err()
    {
        app.egress_signal.send_replace(true);
    }
    process_sessions.shutdown().await;
    capture_sessions.shutdown().await;
    state.takeover = Default::default();
    state.dns.take();
    // Both entry points drop the runtime (joining any remaining cancelled
    // tasks) before finish() verifies platform cleanup and the recovery journal.
    match (result, restore) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error.into()),
        (Ok(()), Err(error)) => {
            Err(error.context("system proxy cleanup failed; recovery remains pending"))
        }
        (Err(error), Err(cleanup)) => Err(anyhow::anyhow!(
            "{error}; system proxy cleanup also failed: {cleanup:#}"
        )),
    }
}
#[derive(Debug, PartialEq, Eq)]
struct WatchCandidate {
    core_text: String,
    nodes: std::result::Result<Vec<astra_model::control::ConfigFileSnapshot>, String>,
    needs_routing: bool,
    routing: std::result::Result<Option<String>, String>,
}

fn read_watch_candidate(core_path: &std::path::Path) -> Option<WatchCandidate> {
    match crate::platform::privilege::elevated_owner_uid() {
        Ok(owner_uid) => read_watch_candidate_with_owner(core_path, owner_uid),
        Err(error) => Some(WatchCandidate {
            core_text: String::new(),
            nodes: Err(format!("{error:#}")),
            needs_routing: false,
            routing: Ok(None),
        }),
    }
}

fn read_watch_candidate_with_owner(
    core_path: &std::path::Path,
    owner_uid: Option<u32>,
) -> Option<WatchCandidate> {
    use astra_model::config::{
        nodes::nodes_path_for, routing::routing_path_for, DOCUMENT_LIMIT, NODES_DOCUMENT_LIMIT,
    };
    use astra_model::control::ConfigFileSnapshot;

    let core_dir = core_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let core_text = if let Some(uid) = owner_uid {
        if let Err(error) = crate::platform::unix_elevated::user_directory(core_dir, uid, false) {
            return Some(WatchCandidate {
                core_text: String::new(),
                nodes: Err(format!("{error:#}")),
                needs_routing: false,
                routing: Ok(None),
            });
        }
        match crate::platform::unix_elevated::read_optional_limited(
            core_path,
            uid,
            DOCUMENT_LIMIT,
            "configuration",
        ) {
            Ok(Some(text)) => text,
            Ok(None) => return None,
            Err(error) => {
                return Some(WatchCandidate {
                    core_text: String::new(),
                    nodes: Err(format!("{error:#}")),
                    needs_routing: false,
                    routing: Ok(None),
                });
            }
        }
    } else {
        crate::read_bounded_file(core_path, DOCUMENT_LIMIT, "configuration").ok()?
    };

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let core_text = {
        let _ = owner_uid;
        crate::read_bounded_file(core_path, DOCUMENT_LIMIT, "configuration").ok()?
    };

    let parsed = (|| -> Result<crate::config::ProxyConfig> {
        let (effective, _) = astra_platform::config_migration::core_for_host(&core_text)?;
        Ok(toml::from_str(&effective)?)
    })();
    let Ok(config) = parsed else {
        return Some(WatchCandidate {
            core_text,
            nodes: Err("invalid core configuration".into()),
            needs_routing: false,
            routing: Ok(None),
        });
    };

    let nodes = (|| -> Result<Vec<ConfigFileSnapshot>> {
        let mut snapshots = Vec::with_capacity(config.node_files.len() + 1);
        for entry in &config.node_files {
            let resolved = astra_model::config::resolve(core_dir, entry);
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let text = if let Some(uid) = owner_uid {
                let resolved_parent = resolved.parent().with_context(|| {
                    format!("node file {} has no parent directory", resolved.display())
                })?;
                if crate::normalize_path_for_match(resolved_parent)
                    != crate::normalize_path_for_match(core_dir)
                {
                    crate::platform::unix_elevated::user_directory(resolved_parent, uid, false)
                        .with_context(|| {
                            format!(
                                "validate external node_files directory {}",
                                resolved_parent.display()
                            )
                        })?;
                }
                crate::platform::unix_elevated::read_limited(
                    &resolved,
                    uid,
                    NODES_DOCUMENT_LIMIT,
                    "node file",
                )?
            } else {
                crate::read_bounded_file(&resolved, NODES_DOCUMENT_LIMIT, "node file")?
            };
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let text = crate::read_bounded_file(&resolved, NODES_DOCUMENT_LIMIT, "node file")?;

            let path = std::fs::canonicalize(&resolved)
                .with_context(|| format!("canonicalize node file {}", resolved.display()))?;
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if let Some(uid) = owner_uid {
                let canonical_parent = path.parent().with_context(|| {
                    format!("node file {} has no parent directory", path.display())
                })?;
                crate::platform::unix_elevated::user_directory(canonical_parent, uid, false)
                    .with_context(|| {
                        format!(
                            "validate node_files directory {}",
                            canonical_parent.display()
                        )
                    })?;
            }
            snapshots.push(ConfigFileSnapshot { path, text });
        }
        let companion = nodes_path_for(core_path);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let companion_text = if let Some(uid) = owner_uid {
            crate::platform::unix_elevated::read_optional_limited(
                &companion,
                uid,
                NODES_DOCUMENT_LIMIT,
                "companion nodes",
            )?
        } else {
            crate::read_optional_bounded_file(&companion, NODES_DOCUMENT_LIMIT, "companion nodes")?
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let companion_text =
            crate::read_optional_bounded_file(&companion, NODES_DOCUMENT_LIMIT, "companion nodes")?;

        if let Some(text) = companion_text {
            let path = std::fs::canonicalize(&companion).unwrap_or(companion);
            snapshots.push(ConfigFileSnapshot { path, text });
        }
        Ok(snapshots)
    })()
    .map_err(|error| format!("{error:#}"));

    let needs_routing = config.needs_routing();
    let routing = if needs_routing {
        let routing_path = routing_path_for(core_path);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let res = if let Some(uid) = owner_uid {
            crate::platform::unix_elevated::read_optional_limited(
                &routing_path,
                uid,
                DOCUMENT_LIMIT,
                "routing configuration",
            )
        } else {
            crate::read_optional_bounded_file(&routing_path, DOCUMENT_LIMIT, "routing configuration")
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let res =
            crate::read_optional_bounded_file(&routing_path, DOCUMENT_LIMIT, "routing configuration");
        res.map_err(|error| format!("{error:#}"))
    } else {
        Ok(None)
    };

    Some(WatchCandidate {
        core_text,
        nodes,
        needs_routing,
        routing,
    })
}

#[cfg(test)]
#[path = "../../test/proxy_runtime_egress_test.rs"]
mod egress_tests;

#[cfg(test)]
mod watch_tests {
    use super::*;

    #[test]
    fn read_watch_candidate_tracks_node_files_and_companion_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let core_path = std::fs::canonicalize(dir.path()).unwrap().join("core.toml");
        let ext_path = dir.path().join("extra.toml");
        let companion_path = astra_model::config::nodes::nodes_path_for(&core_path);
        let routing_path = astra_model::config::routing::routing_path_for(&core_path);

        std::fs::write(
            &ext_path,
            "[[outbounds]]\ntag = 'ext'\nkind = 'socks5'\nserver = '127.0.0.1:2001'\n",
        )
        .unwrap();
        std::fs::write(
            &core_path,
            "watch_config = true\nsocks5_listen = '127.0.0.1:1080'\nnode_files = ['extra.toml']\n",
        )
        .unwrap();
        std::fs::write(&routing_path, "default_action = 'direct'\n").unwrap();

        let first = read_watch_candidate(&core_path).unwrap();
        let first_nodes = first.nodes.as_ref().unwrap();
        assert_eq!(first_nodes.len(), 1);
        assert_eq!(first_nodes[0].path, std::fs::canonicalize(&ext_path).unwrap());

        // Newly created companion .nodes.toml is detected.
        std::fs::write(
            &companion_path,
            "[[outbounds]]\ntag = 'comp'\nkind = 'socks5'\nserver = '127.0.0.1:2002'\n",
        )
        .unwrap();
        let second = read_watch_candidate(&core_path).unwrap();
        assert_ne!(first, second);
        let second_nodes = second.nodes.as_ref().unwrap();
        assert_eq!(second_nodes.len(), 2);
        assert_eq!(
            second_nodes[1].path,
            std::fs::canonicalize(&companion_path).unwrap()
        );

        // Deleted companion .nodes.toml returns to 1 snapshot.
        std::fs::remove_file(&companion_path).unwrap();
        let third = read_watch_candidate(&core_path).unwrap();
        assert_eq!(third, first);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn elevated_watch_and_reload_reject_wrong_owner_and_symlinked_node_files() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let uid = unsafe { libc::geteuid() };
        let dir = tempfile::tempdir().unwrap();
        let profile_dir = std::fs::canonicalize(dir.path()).unwrap().join("profile");
        let ext_dir = std::fs::canonicalize(dir.path()).unwrap().join("ext");
        std::fs::create_dir(&profile_dir).unwrap();
        std::fs::create_dir(&ext_dir).unwrap();
        std::fs::set_permissions(&profile_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&ext_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let core_path = profile_dir.join("core.toml");
        let ext_path = ext_dir.join("shared.toml");
        let companion_path = astra_model::config::nodes::nodes_path_for(&core_path);
        let routing_path = astra_model::config::routing::routing_path_for(&core_path);

        let core_text = "watch_config = true\nsocks5_listen = '127.0.0.1:1080'\nnode_files = ['../ext/shared.toml']\n";
        let ext_text = "[[outbounds]]\ntag = 'ext'\nkind = 'socks5'\nserver = '127.0.0.1:2001'\n";
        let routing_text = "default_action = 'direct'\n";
        std::fs::write(&core_path, core_text).unwrap();
        std::fs::write(&ext_path, ext_text).unwrap();
        std::fs::write(&routing_path, routing_text).unwrap();

        let mut app = crate::platform::unix_elevated::load_elevated_app(&core_path, uid, None).unwrap();
        app.config.tun = None;
        let mut state = State {
            consistency: Default::default(),
            generation: 1,
            generation_counter: Default::default(),
            path: core_path.clone(),
            text: core_text.into(),
            node_files: app.node_file_snapshots(),
            routing_text: routing_text.into(),
            current: Arc::new(ArcSwap::from_pointee(app)),
            listeners: Default::default(),
            takeover: Default::default(),
            dns: None,
            system: Default::default(),
            system_journal: profile_dir.join("journal"),
            group_worker: None,
            outbound_interface: None,
            elevated_tun: true,
        };

        // Symlinked companion .nodes.toml must be rejected by both elevated watch and elevated reload.
        let real_comp = ext_dir.join("real.nodes.toml");
        std::fs::write(
            &real_comp,
            "[[outbounds]]\ntag = 'comp'\nkind = 'socks5'\nserver = '127.0.0.1:2002'\n",
        )
        .unwrap();
        symlink(&real_comp, &companion_path).unwrap();

        let watch = read_watch_candidate_with_owner(&core_path, Some(uid)).unwrap();
        assert!(watch.nodes.is_err());
        assert!(state.reload_with_owner(None, Some(uid)).await.is_err());
        std::fs::remove_file(&companion_path).unwrap();

        // Wrong-owner check on elevated watch & reload.
        let wrong_watch = read_watch_candidate_with_owner(&core_path, Some(uid.wrapping_add(1))).unwrap();
        assert!(wrong_watch.nodes.is_err());
        assert!(state
            .reload_with_owner(None, Some(uid.wrapping_add(1)))
            .await
            .is_err());

        // Symlinked external node_files entry must be rejected by both elevated watch and elevated reload.
        let real_ext = ext_dir.join("real-ext.toml");
        std::fs::rename(&ext_path, &real_ext).unwrap();
        symlink(&real_ext, &ext_path).unwrap();
        let watch = read_watch_candidate_with_owner(&core_path, Some(uid)).unwrap();
        assert!(watch.nodes.is_err());
        assert!(state.reload_with_owner(None, Some(uid)).await.is_err());
        std::fs::remove_file(&ext_path).unwrap();
        std::fs::rename(&real_ext, &ext_path).unwrap();

        // Symlinked Command::Reload target path must be rejected before canonicalize.
        let symlink_core = profile_dir.join("link.toml");
        symlink(&core_path, &symlink_core).unwrap();
        assert!(state
            .reload_with_owner(Some(symlink_core), Some(uid))
            .await
            .is_err());
    }
}
