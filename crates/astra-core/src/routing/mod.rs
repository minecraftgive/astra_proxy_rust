//! Embedded routing engine, resource watcher, and revision-scoped decision cache.
pub mod data;
pub mod engine;
pub(crate) mod mmap_cache;
pub mod resource;
mod watch;

use crate::{config::ProxyConfig, App};
use anyhow::{Context, Result};
use arc_swap::ArcSwap;
use astra_model::config::routing::RoutingConfig;
use astra_model::runtime::Mode;
use astra_model::{Inbound, Network, ProcessInfo, RouteAction, RouteRequest, Target};
use moka::sync::Cache;
use std::{path::Path, sync::Arc, time::Duration};

pub(crate) struct EmbeddedState {
    pub(crate) revision: u64,
    pub(crate) rules: Arc<watch::EmbeddedRules>,
}

#[cfg(test)]
#[path = "../test/embedded_rules_test.rs"]
mod embedded_rules_tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CachedDecision {
    pub(crate) action: RouteAction,
    pub(crate) rule_number: Option<usize>,
    pub(crate) rule_summary: Option<String>,
    pub(crate) source_condition: Option<(String, String)>,
    pub(crate) expanded_index: Option<usize>,
}

#[derive(Clone, Debug)]
pub(crate) struct RouteDecision {
    pub(crate) action: RouteAction,
    pub(crate) rule_number: Option<usize>,
    pub(crate) rule_summary: Option<String>,
    pub(crate) source_condition: Option<(String, String)>,
    pub(crate) rule_revision: Option<u64>,
    pub(crate) expanded_index: Option<usize>,
}

pub(crate) type DecisionCache = Cache<CacheKey, Arc<CachedDecision>>;

enum DecisionOutcome {
    Direct,
    Global,
    Rule {
        cached: Arc<CachedDecision>,
        revision: u64,
    },
}

impl DecisionOutcome {
    fn action_ref(&self) -> &RouteAction {
        static DIRECT: RouteAction = RouteAction::Direct;
        static GLOBAL: std::sync::LazyLock<RouteAction> =
            std::sync::LazyLock::new(|| RouteAction::Proxy("PROXY".into()));
        match self {
            Self::Direct => &DIRECT,
            Self::Global => &GLOBAL,
            Self::Rule { cached, .. } => &cached.action,
        }
    }
}

pub(crate) fn decision_cache(ttl: u64) -> Option<DecisionCache> {
    (ttl > 0).then(|| {
        Cache::builder()
            .max_capacity(8192)
            .time_to_live(Duration::from_secs(ttl))
            .build()
    })
}

pub(crate) struct Query<'a> {
    pub(crate) target: &'a Target,
    pub(crate) inbound: Inbound,
    pub(crate) network: Network,
    pub(crate) process: Option<&'a ProcessInfo>,
    pub(crate) destination_ip: Option<std::net::IpAddr>,
}

#[derive(Clone, Hash, PartialEq, Eq)]
pub(crate) struct CacheKey {
    destination_ip: Option<std::net::IpAddr>,
    target: Target,
    revision: u64,
    network: Network,
    inbound: Inbound,
    process: Option<ProcessInfo>,
}

#[derive(Hash)]
struct CacheKeyRef<'a> {
    destination_ip: Option<std::net::IpAddr>,
    target: &'a Target,
    revision: u64,
    network: Network,
    inbound: Inbound,
    process: Option<&'a ProcessInfo>,
}

impl moka::Equivalent<CacheKey> for CacheKeyRef<'_> {
    fn equivalent(&self, key: &CacheKey) -> bool {
        self.destination_ip == key.destination_ip
            && self.target == &key.target
            && self.revision == key.revision
            && self.network == key.network
            && self.inbound == key.inbound
            && self.process == key.process.as_ref()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RulesReadiness {
    Ready,
    Pending,
    Degraded,
}

struct ReadinessBarrier {
    ready: std::sync::atomic::AtomicBool,
    watch_tx: tokio::sync::watch::Sender<RulesReadiness>,
    sync_lock: std::sync::Mutex<RulesReadiness>,
    sync_cvar: std::sync::Condvar,
}

impl ReadinessBarrier {
    fn ready() -> Arc<Self> {
        let (watch_tx, _) = tokio::sync::watch::channel(RulesReadiness::Ready);
        Arc::new(Self {
            ready: std::sync::atomic::AtomicBool::new(true),
            watch_tx,
            sync_lock: std::sync::Mutex::new(RulesReadiness::Ready),
            sync_cvar: std::sync::Condvar::new(),
        })
    }

    fn pending() -> Arc<Self> {
        let (watch_tx, _) = tokio::sync::watch::channel(RulesReadiness::Pending);
        Arc::new(Self {
            ready: std::sync::atomic::AtomicBool::new(false),
            watch_tx,
            sync_lock: std::sync::Mutex::new(RulesReadiness::Pending),
            sync_cvar: std::sync::Condvar::new(),
        })
    }

    fn mark(&self, state: RulesReadiness) {
        {
            let mut guard = self
                .sync_lock
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            *guard = state;
            self.ready.store(true, std::sync::atomic::Ordering::Release);
            self.sync_cvar.notify_all();
        }
        self.watch_tx.send_replace(state);
    }
}

pub(crate) struct Rules {
    pub(crate) embedded: Option<Arc<ArcSwap<EmbeddedState>>>,
    pub(crate) resource_watch: Option<Arc<tokio::sync::Mutex<watch::ResourceWatch>>>,
    readiness: Arc<ReadinessBarrier>,
}

fn canonical_routing_path(routing_path: &Path) -> std::path::PathBuf {
    std::fs::canonicalize(routing_path).unwrap_or_else(|_| {
        routing_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .and_then(|parent| std::fs::canonicalize(parent).ok())
            .map(|parent| match routing_path.file_name() {
                Some(name) => parent.join(name),
                None => routing_path.to_path_buf(),
            })
            .unwrap_or_else(|| routing_path.to_path_buf())
    })
}

impl Rules {
    pub(crate) fn new(
        config: &ProxyConfig,
        routing: Option<&RoutingConfig>,
        routing_path: &Path,
    ) -> Result<Self> {
        let self_routed = !config.needs_routing();
        let (embedded, resource_watch) = if self_routed {
            (None, None)
        } else {
            let routing =
                routing.context("routing configuration (<name>.routing.toml) is required")?;
            let canonical_routing = canonical_routing_path(routing_path);
            let base = canonical_routing
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let mut resource_watch = watch::ResourceWatch::new(routing, &canonical_routing)?;
            let loader = resource::ResourceLoader::new(resource::LoadPolicy::PreferCache);
            let use_mmap_cache =
                canonical_routing.is_file() && mmap_cache::should_use_mmap_cache(routing);
            let (mut rules, served_stale) =
                watch::load_embedded_from_config(base, routing, &loader, use_mmap_cache)?;
            rules.path = canonical_routing;
            if served_stale || loader.served_stale() {
                resource_watch.trigger_immediate();
            }
            (
                Some(Arc::new(ArcSwap::from_pointee(EmbeddedState {
                    revision: 1,
                    rules: Arc::new(rules),
                }))),
                Some(Arc::new(tokio::sync::Mutex::new(resource_watch))),
            )
        };
        Ok(Self {
            embedded,
            resource_watch,
            readiness: ReadinessBarrier::ready(),
        })
    }

    /// Staged boot constructor (B3):
    /// - If `!config.needs_routing()` or warm B2 `.mmap` cache hits: ready synchronously (< 1-2 ms).
    /// - If cold cache miss (and inside a Tokio runtime): validates config structure synchronously
    ///   and compiles the full rule engine + `.mmap` cache on `spawn_blocking`, allowing listeners
    ///   and Control IPC to bind immediately while `wait_ready().await` prevents any misrouting.
    pub(crate) fn new_staged(
        config: &ProxyConfig,
        routing: Option<&RoutingConfig>,
        routing_path: &Path,
    ) -> Result<Self> {
        if !config.needs_routing() {
            return Ok(Self {
                embedded: None,
                resource_watch: None,
                readiness: ReadinessBarrier::ready(),
            });
        }
        let routing = routing.context("routing configuration (<name>.routing.toml) is required")?;
        routing.validate_structure()?;
        let canonical_routing = canonical_routing_path(routing_path);
        let base = canonical_routing
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut resource_watch = watch::ResourceWatch::new(routing, &canonical_routing)?;

        // Trivial inline-only configs (no geo/external rule-sets and < 64 rules) compile
        // synchronously in microseconds without spawning a background task or touching disk cache.
        if !mmap_cache::should_use_mmap_cache(routing) {
            let loader = resource::ResourceLoader::new(resource::LoadPolicy::PreferCache);
            let (mut rules, served_stale) =
                watch::load_embedded_from_config(base, routing, &loader, false)?;
            rules.path = canonical_routing;
            if served_stale || loader.served_stale() {
                resource_watch.trigger_immediate();
            }
            return Ok(Self {
                embedded: Some(Arc::new(ArcSwap::from_pointee(EmbeddedState {
                    revision: 1,
                    rules: Arc::new(rules),
                }))),
                resource_watch: Some(Arc::new(tokio::sync::Mutex::new(resource_watch))),
                readiness: ReadinessBarrier::ready(),
            });
        }

        // Fast path: warm B2 mmap cache hit -> ready synchronously in < 1-2 ms!
        if let Some((mut rules, served_stale)) = watch::try_load_cached_embedded_from_config(
            base,
            routing,
            resource::LoadPolicy::PreferCache,
        )? {
            rules.path = canonical_routing;
            if served_stale {
                resource_watch.trigger_immediate();
            }
            return Ok(Self {
                embedded: Some(Arc::new(ArcSwap::from_pointee(EmbeddedState {
                    revision: 1,
                    rules: Arc::new(rules),
                }))),
                resource_watch: Some(Arc::new(tokio::sync::Mutex::new(resource_watch))),
                readiness: ReadinessBarrier::ready(),
            });
        }

        // Cold miss: if a Tokio runtime is available, compile in the background.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return Self::new(config, Some(routing), routing_path);
        };

        let placeholder_cfg = RoutingConfig {
            default_action: routing.default_action.clone(),
            direct_local: routing.direct_local,
            rules: Vec::new(),
            rule_sets: Default::default(),
            geoip_database: None,
            geoip_url: None,
            geoip_interval: routing.geoip_interval,
            geosite_database: None,
            geosite_url: None,
            geosite_interval: routing.geosite_interval,
        };
        let placeholder_engine = engine::RuleEngine::compile_with_loader(
            &placeholder_cfg,
            base,
            &resource::ResourceLoader::new(resource::LoadPolicy::ReadOnly),
        )?;
        let embedded = Arc::new(ArcSwap::from_pointee(EmbeddedState {
            revision: 0,
            rules: Arc::new(watch::EmbeddedRules {
                path: canonical_routing.clone(),
                default_action: routing.default_action.clone(),
                engine: placeholder_engine,
            }),
        }));
        let resource_watch = Arc::new(tokio::sync::Mutex::new(resource_watch));
        let readiness = ReadinessBarrier::pending();

        let bg_embedded = embedded.clone();
        let bg_watch = resource_watch.clone();
        let bg_readiness = readiness.clone();
        let bg_base = base.to_path_buf();
        let bg_path = canonical_routing;
        let bg_routing = routing.clone();

        handle.spawn_blocking(move || {
            let loader = resource::ResourceLoader::new(resource::LoadPolicy::PreferCache);
            let use_mmap_cache =
                bg_path.is_file() && mmap_cache::should_use_mmap_cache(&bg_routing);
            match watch::load_embedded_from_config(&bg_base, &bg_routing, &loader, use_mmap_cache) {
                Ok((mut rules, served_stale)) => {
                    rules.path = bg_path;
                    let revision = bg_embedded.load().revision.max(1);
                    bg_embedded.store(Arc::new(EmbeddedState {
                        revision,
                        rules: Arc::new(rules),
                    }));
                    astra_model::observe::gauge!("rule.revision", "当前规则版本", "count")
                        .set(revision);
                    if served_stale || loader.served_stale() {
                        if let Ok(mut guard) = bg_watch.try_lock() {
                            guard.trigger_immediate();
                        }
                    }
                    bg_readiness.mark(RulesReadiness::Ready);
                }
                Err(error) => {
                    tracing::error!(
                        %error,
                        "async staged rule compilation failed; falling back to inline non-geo rules"
                    );
                    if let Ok(fallback) =
                        watch::compile_inline_fallback_embedded(bg_path, &bg_routing)
                    {
                        let revision = bg_embedded.load().revision.max(1);
                        bg_embedded.store(Arc::new(EmbeddedState {
                            revision,
                            rules: Arc::new(fallback),
                        }));
                        astra_model::observe::gauge!("rule.revision", "当前规则版本", "count")
                            .set(revision);
                    }
                    bg_readiness.mark(RulesReadiness::Degraded);
                }
            }
        });

        Ok(Self {
            embedded: Some(embedded),
            resource_watch: Some(resource_watch),
            readiness,
        })
    }

    #[inline]
    pub(crate) fn is_ready(&self) -> bool {
        self.readiness
            .ready
            .load(std::sync::atomic::Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn readiness(&self) -> RulesReadiness {
        *self.readiness.watch_tx.borrow()
    }

    /// Wait until background rule compilation completes.
    /// Fast path is a single `AtomicBool::load(Acquire)` (~0 ns once ready).
    #[inline]
    pub(crate) async fn wait_ready(&self) {
        if self.is_ready() {
            return;
        }
        let mut rx = self.readiness.watch_tx.subscribe();
        let _ = rx
            .wait_for(|state| !matches!(state, RulesReadiness::Pending))
            .await;
    }

    #[inline]
    fn wait_ready_sync(&self) {
        if self.is_ready() {
            return;
        }
        let wait = || {
            let mut guard = self
                .readiness
                .sync_lock
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            while matches!(*guard, RulesReadiness::Pending) {
                guard = self
                    .readiness
                    .sync_cvar
                    .wait(guard)
                    .unwrap_or_else(|err| err.into_inner());
            }
        };
        if tokio::runtime::Handle::try_current()
            .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
        {
            tokio::task::block_in_place(wait);
        } else {
            wait();
        }
    }

    pub(crate) fn revision(&self) -> Option<u64> {
        self.embedded.as_ref().map(|state| state.load().revision)
    }

    pub(crate) fn inherit_revision(&self, old: &Rules) {
        if let (Some(embedded), Some(old_embedded)) = (&self.embedded, &old.embedded) {
            let old_revision = old_embedded.load().revision;
            let current = embedded.load();
            let revision = old_revision.wrapping_add(1).max(1);
            if revision != current.revision {
                embedded.store(Arc::new(EmbeddedState {
                    revision,
                    rules: current.rules.clone(),
                }));
            }
        }
    }

    pub(crate) fn compile_resources(
        config_path: &Path,
        base: &Path,
        routing: &RoutingConfig,
    ) -> Result<Arc<watch::EmbeddedRules>> {
        let (mut rules, _) = watch::load_embedded_from_config(
            base,
            routing,
            &resource::ResourceLoader::default(),
            config_path.is_file() && mmap_cache::should_use_mmap_cache(routing),
        )?;
        rules.path = config_path.to_path_buf();
        Ok(Arc::new(rules))
    }

    pub(crate) fn commit_resources(&self, rules: Arc<watch::EmbeddedRules>) -> Result<u64> {
        let embedded = self
            .embedded
            .as_ref()
            .context("embedded rule engine is not enabled")?;
        let current = embedded.load();
        let revision = current.revision.wrapping_add(1).max(1);
        embedded.store(Arc::new(EmbeddedState { revision, rules }));
        astra_model::observe::gauge!("rule.revision", "当前规则版本", "count").set(revision);
        Ok(revision)
    }

    #[cfg(test)]
    pub(crate) fn reload_resources(&self, base: &Path, routing: &RoutingConfig) -> Result<u64> {
        let embedded = self
            .embedded
            .as_ref()
            .context("embedded rule engine is not enabled")?;
        let config_path = embedded.load().rules.path.clone();
        let rules = Self::compile_resources(&config_path, base, routing)?;
        self.commit_resources(rules)
    }

    pub(crate) fn explain_route(
        &self,
        request: RouteRequest,
    ) -> std::result::Result<astra_model::control::RouteExplanation, String> {
        let Some(embedded) = &self.embedded else {
            return Err(
                "Route explanation requires routing rules (disabled in self-routed mode)".into(),
            );
        };
        self.wait_ready_sync();
        let state = embedded.load();
        state.rules.explain(state.revision, request)
    }

    pub(crate) fn resolve_condition(
        &self,
        revision: Option<u64>,
        expanded_index: Option<usize>,
        fallback: Option<&(String, String)>,
    ) -> Option<(String, String)> {
        if let (Some(rev), Some(idx), Some(embedded)) = (revision, expanded_index, &self.embedded) {
            let state = embedded.load();
            if state.revision == rev {
                if let Some(cond) = state.rules.engine.condition_at(idx) {
                    return Some(cond);
                }
            }
        }
        fallback.cloned()
    }

    pub(crate) fn decide(
        &self,
        mode: Mode,
        cache: Option<&DecisionCache>,
        query: Query<'_>,
    ) -> Result<RouteAction> {
        self.observe_decision(mode, cache, &query).map(|outcome| match outcome {
            DecisionOutcome::Direct => RouteAction::Direct,
            DecisionOutcome::Global => RouteAction::Proxy("PROXY".into()),
            DecisionOutcome::Rule { cached, .. } => match Arc::try_unwrap(cached) {
                Ok(owned) => owned.action,
                Err(shared) => shared.action.clone(),
            },
        })
    }

    pub(crate) fn decide_detailed(
        &self,
        mode: Mode,
        cache: Option<&DecisionCache>,
        query: Query<'_>,
    ) -> Result<RouteDecision> {
        self.observe_decision(mode, cache, &query).map(|outcome| match outcome {
            DecisionOutcome::Direct => RouteDecision {
                action: RouteAction::Direct,
                rule_number: None,
                rule_summary: Some("mode: direct".into()),
                source_condition: None,
                rule_revision: None,
                expanded_index: None,
            },
            DecisionOutcome::Global => RouteDecision {
                action: RouteAction::Proxy("PROXY".into()),
                rule_number: None,
                rule_summary: Some("mode: global".into()),
                source_condition: None,
                rule_revision: None,
                expanded_index: None,
            },
            DecisionOutcome::Rule { cached, revision } => match Arc::try_unwrap(cached) {
                Ok(owned) => RouteDecision {
                    action: owned.action,
                    rule_number: owned.rule_number,
                    rule_summary: owned.rule_summary,
                    source_condition: owned.source_condition,
                    rule_revision: Some(revision),
                    expanded_index: owned.expanded_index,
                },
                Err(shared) => RouteDecision {
                    action: shared.action.clone(),
                    rule_number: shared.rule_number,
                    rule_summary: shared.rule_summary.clone(),
                    source_condition: shared.source_condition.clone(),
                    rule_revision: Some(revision),
                    expanded_index: shared.expanded_index,
                },
            },
        })
    }

    fn observe_decision(
        &self,
        mode: Mode,
        cache: Option<&DecisionCache>,
        query: &Query<'_>,
    ) -> Result<DecisionOutcome> {
        let Query {
            target,
            inbound,
            network,
            process,
            destination_ip,
        } = *query;
        let operation = astra_model::observe::operation!("routing", "路由决策");
        let result = self.decide_inner(mode, cache, query);
        operation.finish(result.is_ok());
        match &result {
            Ok(outcome) => {
                let action = outcome.action_ref();
                match action {
                    RouteAction::Direct => {
                        astra_model::observe::counter!("routing.direct", "路由：直连决策").add(1)
                    }
                    RouteAction::Block => {
                        astra_model::observe::counter!("routing.block", "路由：拦截决策").add(1)
                    }
                    RouteAction::Proxy(_) => {
                        astra_model::observe::counter!("routing.proxy", "路由：代理决策").add(1)
                    }
                }
                tracing::debug!(target:"astra_route",phase="route",host=?target.host,port=target.port,?destination_ip,?inbound,?network,?process,?action,"route selected");
            }
            Err(error) => {
                tracing::debug!(target:"astra_route",phase="route_failed",host=?target.host,port=target.port,?inbound,?network,%error,"routing failed")
            }
        }
        result
    }

    fn decide_inner(
        &self,
        mode: Mode,
        cache: Option<&DecisionCache>,
        query: &Query<'_>,
    ) -> Result<DecisionOutcome> {
        let Query {
            target,
            inbound,
            network,
            process,
            destination_ip,
        } = *query;
        match mode {
            Mode::Direct => {
                astra_model::observe::counter!("routing.cache_bypass", "路由缓存：绕过查询").add(1);
                return Ok(DecisionOutcome::Direct);
            }
            Mode::Global => {
                astra_model::observe::counter!("routing.cache_bypass", "路由缓存：绕过查询").add(1);
                return Ok(DecisionOutcome::Global);
            }
            Mode::Rule => {}
        }
        let embedded = self
            .embedded
            .as_ref()
            .context("routing engine is not configured")?;
        self.wait_ready_sync();
        let state = embedded.load();
        let revision = state.revision;
        let key = CacheKeyRef {
            destination_ip,
            revision,
            target,
            network,
            inbound,
            process,
        };
        if let Some(cache) = cache {
            if let Some(cached) = cache.get(&key) {
                astra_model::observe::counter!("routing.cache_hits", "路由缓存：命中").add(1);
                return Ok(DecisionOutcome::Rule { cached, revision });
            }
            astra_model::observe::counter!("routing.cache_misses", "路由缓存：未命中").add(1);
        } else {
            astra_model::observe::counter!("routing.cache_bypass", "路由缓存：绕过查询").add(1);
        }
        let decision = state
            .rules
            .engine
            .decision_query(destination_ip, target, network, process);
        let rule_number = decision.path.rule_number();
        let rule_summary = decision.path.rule_summary();
        let expanded_index = decision.path.expanded_index();
        let source_condition = decision.path.source_condition();
        let cached = Arc::new(CachedDecision {
            action: decision.action,
            rule_number,
            rule_summary,
            source_condition,
            expanded_index,
        });
        if let Some(cache) = cache {
            let key = CacheKey {
                destination_ip,
                revision,
                target: target.clone(),
                network,
                inbound,
                process: process.cloned(),
            };
            cache.insert(key, Arc::clone(&cached));
            astra_model::observe::counter!("routing.cache_inserts", "路由缓存：写入").add(1);
        }
        Ok(DecisionOutcome::Rule { cached, revision })
    }
}

impl App {
    pub async fn route(&self, target: &Target, inbound: Inbound) -> Result<RouteAction> {
        self.route_network(target, inbound, Network::Tcp).await
    }

    pub(crate) fn policy_action(
        &self,
        target: &Target,
        inbound: Inbound,
        network: Network,
    ) -> Result<RouteAction> {
        let restored = self.restore_fake_target(target)?;
        let query = Query {
            target: &restored,
            inbound,
            network,
            process: None,
            destination_ip: None,
        };
        self.rules
            .decide(self.overrides.load().mode, self.cache.as_ref(), query)
    }

    /// A policy query previews groups without advancing a balancing selector.
    pub async fn route_network(
        &self,
        target: &Target,
        inbound: Inbound,
        network: Network,
    ) -> Result<RouteAction> {
        self.rules.wait_ready().await;
        let action = self.policy_action(target, inbound, network)?;
        if matches!(action, RouteAction::Proxy(_))
            && self.resolve_action(&action).await? == RouteAction::Block
        {
            return Ok(RouteAction::Block);
        }
        Ok(action)
    }
}

#[cfg(test)]
#[path = "../test/rules_cache_test.rs"]
mod cache_tests;

#[cfg(test)]
#[path = "../test/routing_mmap_staged_test.rs"]
mod mmap_staged_tests;
