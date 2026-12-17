//! Embedded routing engine, resource watcher, and revision-scoped decision cache.
pub mod data;
pub mod engine;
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

pub(crate) struct Rules {
    pub(crate) embedded: Option<Arc<ArcSwap<EmbeddedState>>>,
    pub(crate) resource_watch: Option<tokio::sync::Mutex<watch::ResourceWatch>>,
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
            let canonical_routing = std::fs::canonicalize(routing_path).unwrap_or_else(|_| {
                routing_path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .and_then(|parent| std::fs::canonicalize(parent).ok())
                    .map(|parent| match routing_path.file_name() {
                        Some(name) => parent.join(name),
                        None => routing_path.to_path_buf(),
                    })
                    .unwrap_or_else(|| routing_path.to_path_buf())
            });
            let base = canonical_routing
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let mut resource_watch = watch::ResourceWatch::new(routing, &canonical_routing)?;
            let loader = resource::ResourceLoader::new(resource::LoadPolicy::PreferCache);
            let mut rules = watch::load_embedded_from_config(base, routing, &loader)?;
            rules.path = canonical_routing;
            if loader.served_stale() {
                resource_watch.trigger_immediate();
            }
            (
                Some(Arc::new(ArcSwap::from_pointee(EmbeddedState {
                    revision: 1,
                    rules: Arc::new(rules),
                }))),
                Some(tokio::sync::Mutex::new(resource_watch)),
            )
        };
        Ok(Self {
            embedded,
            resource_watch,
        })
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
        let mut rules =
            watch::load_embedded_from_config(base, routing, &resource::ResourceLoader::default())?;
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
