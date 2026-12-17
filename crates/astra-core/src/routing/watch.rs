use super::data;
use super::engine::{RoutingConfig, RuleEngine};
use super::resource::ResourceLoader;
use anyhow::Result;
use astra_ipc::API_VERSION;
use astra_model::RouteRequest;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(crate) struct ResourceWatch {
    paths: Vec<PathBuf>,
    stamps: Vec<Option<(std::time::SystemTime, u64)>>,
    pub(crate) next: Option<std::time::Instant>,
    interval: u64,
}

impl ResourceWatch {
    pub(crate) fn new(config: &RoutingConfig, path: &Path) -> Result<Self> {
        anyhow::ensure!(
            config.geoip_interval <= 31_536_000,
            "geoip_interval exceeds one year"
        );
        anyhow::ensure!(
            config.geosite_interval <= 31_536_000,
            "geosite_interval exceeds one year"
        );
        let base = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut paths = Vec::new();
        let mut intervals = Vec::new();
        for source in config.rule_sets.values() {
            if !source.enabled {
                continue;
            }
            if let Some(file) = &source.path {
                paths.push(data::resolve(base, file));
            }
            if source.url.is_some() {
                intervals.push(source.interval.max(1));
            }
        }
        if let Some(file) = &config.geoip_database {
            paths.push(data::resolve(base, file));
        }
        if config.geoip_url.is_some() {
            intervals.push(config.geoip_interval.max(1));
        }
        if let Some(file) = &config.geosite_database {
            paths.push(data::resolve(base, file));
        }
        if config.geosite_url.is_some() {
            intervals.push(config.geosite_interval.max(1));
        }
        let config_identity = std::fs::canonicalize(path)
            .unwrap_or_else(|_| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
        let mut unique = std::collections::HashSet::new();
        for resource in &paths {
            let resolved = std::fs::canonicalize(resource).unwrap_or_else(|_| {
                std::path::absolute(resource).unwrap_or_else(|_| resource.clone())
            });
            anyhow::ensure!(
                resolved != config_identity,
                "resource path must differ from the rule configuration"
            );
            anyhow::ensure!(
                unique.insert(resolved),
                "resource cache paths must be unique"
            );
        }
        let interval = intervals.into_iter().min().unwrap_or(30);
        let mut out = Self {
            paths,
            stamps: Vec::new(),
            next: None,
            interval,
        };
        out.stamps = out.snapshot();
        if config.geoip_url.is_some()
            || config.geosite_url.is_some()
            || config
                .rule_sets
                .values()
                .any(|source| source.enabled && source.url.is_some())
        {
            out.next = Some(std::time::Instant::now() + std::time::Duration::from_secs(interval));
        }
        Ok(out)
    }

    pub(crate) fn trigger_immediate(&mut self) {
        self.next = Some(std::time::Instant::now());
    }

    fn snapshot(&self) -> Vec<Option<(std::time::SystemTime, u64)>> {
        self.paths
            .iter()
            .map(|path| {
                std::fs::metadata(path)
                    .ok()
                    .and_then(|m| m.modified().ok().map(|time| (time, m.len())))
            })
            .collect()
    }

    pub(crate) fn due(&self, local: bool) -> bool {
        self.next
            .is_some_and(|next| std::time::Instant::now() >= next)
            || (local && self.snapshot() != self.stamps)
    }

    pub(crate) fn attempted(&mut self) {
        self.stamps = self.snapshot();
        if self.next.is_some() {
            self.next =
                Some(std::time::Instant::now() + std::time::Duration::from_secs(self.interval));
        }
    }
}

pub struct EmbeddedRules {
    pub path: PathBuf,
    pub default_action: String,
    pub engine: RuleEngine,
}

impl EmbeddedRules {
    pub fn explain(
        &self,
        revision: u64,
        request: RouteRequest,
    ) -> std::result::Result<astra_model::control::RouteExplanation, String> {
        if request.target.host.is_empty()
            || request.target.host.len() > 253
            || request.target.port == 0
        {
            return Err("Invalid route explanation request".to_owned());
        }
        if let Some(ip) = request.destination_ip {
            if astra_model::is_fake_ip(ip) {
                return Err(format!(
                    "Invalid route explanation request: destination_ip {ip} is a synthetic Fake-IP (198.18.0.0/15)"
                ));
            }
        }
        let decision = self.engine.decision(&request);
        Ok(astra_model::control::RouteExplanation {
            api_version: API_VERSION,
            pid: std::process::id(),
            revision,
            config: self.path.clone(),
            request,
            action: decision.action,
            path: decision.path.to_string(),
            default_action: self.default_action.clone(),
            condition: self.engine.matched_condition(&decision.path),
            rule_number: decision.path.rule_number(),
        })
    }
}

pub(crate) fn load_embedded_from_config(
    base: &Path,
    config: &RoutingConfig,
    loader: &ResourceLoader,
    use_mmap_cache: bool,
) -> Result<(EmbeddedRules, bool)> {
    let base = if base.as_os_str().is_empty() {
        Path::new(".")
    } else {
        base
    };
    let (engine, served_stale) = if use_mmap_cache {
        RuleEngine::compile_with_cache(config, base, loader)?
    } else {
        let engine = RuleEngine::compile_with_loader(config, base, loader)?;
        (engine, loader.served_stale())
    };
    Ok((
        EmbeddedRules {
            path: base.to_path_buf(),
            default_action: config.default_action.clone(),
            engine,
        },
        served_stale,
    ))
}

pub(crate) fn try_load_cached_embedded_from_config(
    base: &Path,
    config: &RoutingConfig,
    policy: super::resource::LoadPolicy,
) -> Result<Option<(EmbeddedRules, bool)>> {
    let base = if base.as_os_str().is_empty() {
        Path::new(".")
    } else {
        base
    };
    let Some((engine, served_stale)) = RuleEngine::try_load_cached(config, base, policy)? else {
        return Ok(None);
    };
    Ok(Some((
        EmbeddedRules {
            path: base.to_path_buf(),
            default_action: config.default_action.clone(),
            engine,
        },
        served_stale,
    )))
}

pub(crate) fn compile_inline_fallback_embedded(
    path: PathBuf,
    config: &RoutingConfig,
) -> Result<EmbeddedRules> {
    let engine = RuleEngine::compile_inline_fallback(config)?;
    Ok(EmbeddedRules {
        path,
        default_action: config.default_action.clone(),
        engine,
    })
}
