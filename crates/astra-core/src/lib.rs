pub mod platform;
pub use platform::entry;
pub use proxy::runtime::run_with_lifeline;
/// Set by the sudo hand-off before the runtime starts; the elevated TUN mode
/// lives only in this process and is never written back to the overrides file.
pub(crate) static ELEVATED_TUN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
mod proxy;
pub mod routing;
use platform::system_proxy;
mod config;
use platform::egress;
mod inbound;
pub use astra_protocols::native;
pub use astra_protocols::outbound;
pub use astra_protocols::tuic;
use inbound::packet;
use platform::mode_config;
use platform::transparent;
use platform::tun;
use proxy::limit;
use proxy::runtime;
mod diagnostics;
mod dns;
mod subscription;
pub use astra_protocols::xhttp;
use proxy::udp;

use anyhow::{bail, Context, Result};
use config::{OutboundConfig, ProxyConfig, ProxyConfigExt};
use std::{collections::HashMap, sync::Arc};

/// Established flows retain only this signal, not the configuration generation.
#[derive(Clone)]
pub(crate) struct EgressSignal(Arc<tokio::sync::watch::Sender<bool>>);
impl EgressSignal {
    pub(crate) async fn cancelled(&self) {
        let mut changed = self.0.subscribe();
        let _ = changed.wait_for(|changed| *changed).await;
    }
    pub(crate) fn send_replace(&self, value: bool) {
        self.0.send_replace(value);
    }
}
impl Default for EgressSignal {
    fn default() -> Self {
        Self(Arc::new(tokio::sync::watch::channel(false).0))
    }
}

pub struct App {
    // Documents and decision caches belong to the active App, not to an
    // admitted UDP association which may need to route additional targets.
    source_text: String,
    node_sources: Vec<config::NodeSource>,
    node_subscriptions: Vec<subscription::NodeFileSubscription>,
    routing_text: String,
    base_system_proxy: Option<mode_config::SystemProxy>,
    base_tun: Option<mode_config::Tun>,
    base_egress: astra_model::config::proxy::EgressConfig,
    subscription_cache: Option<Arc<subscription::OverlayState>>,
    runtime_chains: std::collections::BTreeMap<String, Vec<String>>,
    cache: Option<routing::DecisionCache>,
    routing: Arc<RoutingContext>,
}

/// Routing resources shared by flows admitted under one configuration.
/// Kept separate so a SOCKS UDP association can preserve its routing semantics
/// without retaining old documents or the generation's decision cache.
#[doc(hidden)]
pub struct RoutingContext {
    metrics: Arc<proxy::traffic::Metrics>,
    overrides: Arc<arc_swap::ArcSwap<astra_model::runtime::Overrides>>,
    egress_signal: EgressSignal,
    direct_routes: Arc<arc_swap::ArcSwap<egress::DirectRouteTable>>,
    dns: Option<astra_dns::Resolver>,
    /// Lookup-only resolver used when the DNS service is absent or disabled,
    /// so local hostname resolution stays encrypted unless explicitly bypassed.
    lookup_dns: Option<astra_dns::Resolver>,
    proxy_domains: Arc<std::collections::HashSet<String>>,
    config: ProxyConfig,
    routing_config: Option<Arc<astra_model::config::routing::RoutingConfig>>,
    route_leases: Vec<Arc<tun::OwnedRoute>>,
    outbounds: Arc<HashMap<String, OutboundConfig>>,
    groups: proxy::groups::Groups,
    rules: Arc<routing::Rules>,
    chain_base: std::path::PathBuf,
    chain_cache: moka::sync::Cache<
        (Vec<String>, Option<String>, Vec<(String, u64)>),
        Arc<native::NativeOutbound>,
    >,
    native: Arc<native::Registry>,
    native_interfaces: Arc<moka::sync::Cache<String, Arc<native::Registry>>>,
    udp_permits: Arc<limit::Limit>,
    permits: Arc<limit::Limit>,
}

impl std::ops::Deref for App {
    type Target = RoutingContext;
    fn deref(&self) -> &Self::Target {
        &self.routing
    }
}
impl std::ops::DerefMut for App {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // Routing resources are mutable only while preparing a candidate;
        // once published, App itself is behind Arc and mutations use locks.
        Arc::get_mut(&mut self.routing).expect("routing generation already published")
    }
}

impl App {
    fn routing_view(routing: Arc<RoutingContext>) -> Self {
        Self {
            source_text: String::new(),
            node_sources: Vec::new(),
            node_subscriptions: Vec::new(),
            routing_text: String::new(),
            base_system_proxy: None,
            base_tun: None,
            base_egress: Default::default(),
            subscription_cache: None,
            runtime_chains: Default::default(),
            cache: None,
            routing,
        }
    }

    pub(crate) fn node_file_snapshots(&self) -> Vec<astra_model::control::ConfigFileSnapshot> {
        self.node_sources
            .iter()
            .map(|source| astra_model::control::ConfigFileSnapshot {
                path: source.path.clone(),
                text: source.text.clone(),
            })
            .collect()
    }

    pub(crate) fn has_subscriptions(&self) -> bool {
        !self.config.subscriptions.is_empty() || !self.node_subscriptions.is_empty()
    }
}

pub(crate) struct BundleNodeOverride {
    pub(crate) path: std::path::PathBuf,
    pub(crate) text: Option<String>,
}

pub(crate) enum NodeOverrides {
    Disk,
    Snapshots(Vec<astra_model::control::ConfigFileSnapshot>),
    Bundle(Vec<BundleNodeOverride>),
}

pub(crate) enum RoutingOverride {
    Disk,
    Text(Option<String>),
}

fn clean_lexical_path(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else {
                    out.push(component.as_os_str());
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

pub(crate) fn normalize_path_for_match(path: &std::path::Path) -> std::path::PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let parent = if parent.as_os_str().is_empty() {
            std::path::Path::new(".")
        } else {
            parent
        };
        if let Ok(canonical_parent) = std::fs::canonicalize(parent) {
            return canonical_parent.join(name);
        }
    }
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    clean_lexical_path(&abs)
}

fn abs_dir(dir: &std::path::Path) -> Result<std::path::PathBuf> {
    if dir.as_os_str().is_empty() {
        Ok(std::env::current_dir()?)
    } else {
        Ok(std::path::absolute(dir)?)
    }
}

pub(crate) fn read_bounded_file(
    path: &std::path::Path,
    limit: usize,
    label: &str,
) -> Result<String> {
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(path)
        .with_context(|| format!("read {label} {}", path.display()))?
        .take(limit as u64 + 1)
        .read_to_string(&mut text)
        .with_context(|| format!("read {label} {}", path.display()))?;
    anyhow::ensure!(
        text.len() <= limit,
        "{label} {} exceeds {} bytes",
        path.display(),
        limit
    );
    Ok(text)
}

pub(crate) fn read_optional_bounded_file(
    path: &std::path::Path,
    limit: usize,
    label: &str,
) -> Result<Option<String>> {
    use std::io::Read;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("read {label} {}", path.display()));
        }
    };
    let mut text = String::new();
    file.take(limit as u64 + 1)
        .read_to_string(&mut text)
        .with_context(|| format!("read {label} {}", path.display()))?;
    anyhow::ensure!(
        text.len() <= limit,
        "{label} {} exceeds {} bytes",
        path.display(),
        limit
    );
    Ok(Some(text))
}

fn load_node_sources(
    core_path: &std::path::Path,
    node_files_decl: &[String],
    overrides: &NodeOverrides,
) -> Result<Vec<(config::NodeSource, astra_model::config::nodes::NodesConfig)>> {
    use astra_model::config::{nodes, NODES_DOCUMENT_LIMIT};
    let core_dir = core_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let abs_core_dir = abs_dir(core_dir)?;
    let companion_path = nodes::nodes_path_for(core_path);
    let companion_norm = normalize_path_for_match(&companion_path);

    let mut sources = Vec::with_capacity(node_files_decl.len() + 1);
    let mut seen_canonical = std::collections::HashSet::with_capacity(node_files_decl.len());

    for entry in node_files_decl {
        let resolved = astra_model::config::resolve(core_dir, entry);
        let resolved_norm = normalize_path_for_match(&resolved);
        anyhow::ensure!(
            resolved_norm != companion_norm,
            "companion .nodes.toml is loaded automatically; remove it from node_files: {entry}"
        );

        let (canonical, text) = match overrides {
            NodeOverrides::Snapshots(snapshots) => {
                let snapshot = snapshots
                    .iter()
                    .find(|s| {
                        s.path == resolved || normalize_path_for_match(&s.path) == resolved_norm
                    })
                    .with_context(|| format!("missing node file snapshot {}", resolved.display()))?;
                (normalize_path_for_match(&snapshot.path), snapshot.text.clone())
            }
            NodeOverrides::Bundle(bundle) => {
                if let Some(item) = bundle
                    .iter()
                    .find(|item| normalize_path_for_match(&item.path) == resolved_norm)
                {
                    let Some(text) = item.text.as_ref() else {
                        bail!("read node file {}: file removed or absent", resolved.display());
                    };
                    let canonical =
                        std::fs::canonicalize(&resolved).unwrap_or_else(|_| resolved_norm.clone());
                    (canonical, text.clone())
                } else {
                    let text = read_bounded_file(&resolved, NODES_DOCUMENT_LIMIT, "node file")?;
                    let canonical = std::fs::canonicalize(&resolved)
                        .with_context(|| format!("canonicalize node file {}", resolved.display()))?;
                    (canonical, text)
                }
            }
            NodeOverrides::Disk => {
                let text = read_bounded_file(&resolved, NODES_DOCUMENT_LIMIT, "node file")?;
                let canonical = std::fs::canonicalize(&resolved)
                    .with_context(|| format!("canonicalize node file {}", resolved.display()))?;
                (canonical, text)
            }
        };

        anyhow::ensure!(
            canonical != companion_norm,
            "companion .nodes.toml is loaded automatically; remove it from node_files: {entry}"
        );
        anyhow::ensure!(
            seen_canonical.insert(canonical.clone()),
            "duplicate node_files path: {}",
            canonical.display()
        );
        anyhow::ensure!(
            text.len() <= NODES_DOCUMENT_LIMIT,
            "node file {} exceeds {} MiB",
            canonical.display(),
            NODES_DOCUMENT_LIMIT / (1024 * 1024)
        );
        let parsed = nodes::validate_nodes_text(&text)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("validate node file {}", canonical.display()))?;
        let base_dir = abs_dir(
            canonical
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(core_dir),
        )?;
        sources.push((
            config::NodeSource {
                path: canonical,
                base_dir,
                text,
                kind: config::NodeSourceKind::External,
            },
            parsed,
        ));
    }

    let companion_loaded: Option<(std::path::PathBuf, String)> = match overrides {
        NodeOverrides::Snapshots(snapshots) => snapshots
            .iter()
            .find(|s| s.path == companion_path || normalize_path_for_match(&s.path) == companion_norm)
            .map(|s| (s.path.clone(), s.text.clone())),
        NodeOverrides::Bundle(bundle) => {
            if let Some(item) = bundle
                .iter()
                .find(|item| normalize_path_for_match(&item.path) == companion_norm)
            {
                item.text.as_ref().map(|text| {
                    let comp_path = std::fs::canonicalize(&companion_path)
                        .unwrap_or_else(|_| companion_path.clone());
                    (comp_path, text.clone())
                })
            } else {
                read_optional_bounded_file(&companion_path, NODES_DOCUMENT_LIMIT, "companion nodes")?
                    .map(|text| {
                        let comp_path = std::fs::canonicalize(&companion_path)
                            .unwrap_or_else(|_| companion_path.clone());
                        (comp_path, text)
                    })
            }
        }
        NodeOverrides::Disk => {
            read_optional_bounded_file(&companion_path, NODES_DOCUMENT_LIMIT, "companion nodes")?
                .map(|text| {
                    let comp_path = std::fs::canonicalize(&companion_path)
                        .unwrap_or_else(|_| companion_path.clone());
                    (comp_path, text)
                })
        }
    };

    if let Some((comp_path, text)) = companion_loaded {
        anyhow::ensure!(
            text.len() <= NODES_DOCUMENT_LIMIT,
            "companion nodes {} exceeds {} MiB",
            comp_path.display(),
            NODES_DOCUMENT_LIMIT / (1024 * 1024)
        );
        let parsed = nodes::validate_nodes_text(&text)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("validate companion nodes {}", comp_path.display()))?;
        sources.push((
            config::NodeSource {
                path: comp_path,
                base_dir: abs_core_dir,
                text,
                kind: config::NodeSourceKind::Companion,
            },
            parsed,
        ));
    }

    Ok(sources)
}

fn exclude_dns_domains(
    dns: &mut astra_dns::Resolver,
    proxy_domains: &std::collections::HashSet<String>,
    config: &ProxyConfig,
    node_subscriptions: &[subscription::NodeFileSubscription],
) {
    for domain in proxy_domains {
        dns.exclude_domain(domain);
    }
    for subscription in config
        .subscriptions
        .values()
        .chain(node_subscriptions.iter().map(|entry| &entry.settings))
    {
        if let Ok(uri) = url::Url::parse(&subscription.url) {
            if let Some(host) = uri.host_str() {
                dns.exclude_domain(host);
            }
        }
    }
}

impl App {
    fn load(path: &std::path::Path) -> Result<Self> {
        Self::load_with_staging(path, false)
    }

    pub(crate) fn load_staged(path: &std::path::Path) -> Result<Self> {
        Self::load_with_staging(path, true)
    }

    fn load_with_staging(path: &std::path::Path, staged_rules: bool) -> Result<Self> {
        if let Some(uid) = platform::privilege::elevated_owner_uid()? {
            #[cfg(target_os = "macos")]
            {
                let abs_path = std::path::absolute(path)?;
                return platform::unix_elevated::load_elevated_app(&abs_path, uid, None);
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = uid;
            }
        }
        let path = std::fs::canonicalize(path)?;
        let source_text =
            read_bounded_file(&path, astra_model::config::DOCUMENT_LIMIT, "configuration")?;
        Self::from_bundle_inner(
            &path,
            source_text,
            NodeOverrides::Disk,
            RoutingOverride::Disk,
            None,
            None,
            staged_rules,
        )
    }
    #[cfg(test)]
    fn from_text(path: &std::path::Path, source_text: String) -> Result<Self> {
        Self::from_texts(path, source_text, None)
    }
    #[cfg(test)]
    fn from_texts(
        path: &std::path::Path,
        source_text: String,
        routing_override: Option<String>,
    ) -> Result<Self> {
        let routing = match routing_override {
            Some(text) => RoutingOverride::Text(Some(text)),
            None => RoutingOverride::Disk,
        };
        Self::from_bundle(path, source_text, NodeOverrides::Disk, routing, None)
    }
    pub(crate) fn from_bundle(
        path: &std::path::Path,
        source_text: String,
        node_overrides: NodeOverrides,
        routing_override: RoutingOverride,
        overlay: Option<&astra_model::config::subscription::SubscriptionOverlayCache>,
    ) -> Result<Self> {
        Self::from_bundle_with_rules(
            path,
            source_text,
            node_overrides,
            routing_override,
            overlay,
            None,
        )
    }

    pub(crate) fn from_bundle_with_rules(
        path: &std::path::Path,
        source_text: String,
        node_overrides: NodeOverrides,
        routing_override: RoutingOverride,
        overlay: Option<&astra_model::config::subscription::SubscriptionOverlayCache>,
        reuse_rules: Option<Arc<routing::Rules>>,
    ) -> Result<Self> {
        Self::from_bundle_inner(
            path,
            source_text,
            node_overrides,
            routing_override,
            overlay,
            reuse_rules,
            false,
        )
    }

    fn from_bundle_inner(
        path: &std::path::Path,
        source_text: String,
        node_overrides: NodeOverrides,
        routing_override: RoutingOverride,
        overlay: Option<&astra_model::config::subscription::SubscriptionOverlayCache>,
        reuse_rules: Option<Arc<routing::Rules>>,
        staged_rules: bool,
    ) -> Result<Self> {
        // Keep source_text for watch/digest comparisons; only the migrated profile is executed.
        let (table, warning) = astra_platform::config_migration::core_table_for_host(&source_text)?;
        if let Some(warning) = warning {
            eprintln!("WARN {warning}");
        }
        let mut config: ProxyConfig = table.try_into()?;
        astra_platform::instance_settings::Client::apply(
            &astra_platform::storage::runtime_root()?,
            path,
            &mut config,
        )?;
        config.validate_local()?;
        let base_system_proxy = config.system_proxy.clone();
        let base_tun = config.tun.clone();
        let base_egress = config.egress.clone();
        let mut dns = config
            .dns
            .clone()
            .filter(|dns| dns.enable)
            .map(astra_dns::Resolver::new)
            .transpose()?;
        if let (Some(resolver), Some(tun)) = (&mut dns, &mut config.tun) {
            inbound::configure_tun(resolver, tun)?;
        }

        let loaded_node_sources = load_node_sources(path, &config.node_files, &node_overrides)?;
        let mut node_sources = Vec::with_capacity(loaded_node_sources.len());
        let core_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        let abs_core_dir = abs_dir(core_dir)?;

        let core_defined_groups: std::collections::HashSet<String> =
            config.proxy_groups.keys().cloned().collect();
        let mut node_group_sources: HashMap<String, (astra_model::groups::Group, String)> =
            HashMap::new();
        let mut node_subscriptions: Vec<subscription::NodeFileSubscription> = Vec::new();
        let mut pending_node_sub_groups: Vec<(String, Vec<String>)> = Vec::new();
        let mut merged_sourced: Vec<(OutboundConfig, String)> = Vec::new();
        for (source, parsed) in loaded_node_sources {
            let label = source.path.display().to_string();
            let mut source_tags = Vec::with_capacity(parsed.outbounds.len());
            for mut outbound in parsed.outbounds {
                source_tags.push(outbound.tag().to_owned());
                outbound.resolve_relative_paths(&source.base_dir);
                merged_sourced.push((outbound, label.clone()));
            }
            for (gname, group) in parsed.proxy_groups {
                if gname == "PROXY" {
                    match config.proxy_groups.get_mut("PROXY") {
                        Some(existing) => {
                            for member in group.members {
                                if !existing.members.contains(&member) {
                                    existing.members.push(member);
                                }
                            }
                        }
                        None => {
                            config.proxy_groups.insert("PROXY".into(), group);
                        }
                    }
                } else if core_defined_groups.contains(&gname) {
                    continue;
                } else if let Some((prev_group, prev_label)) = node_group_sources.get(&gname) {
                    anyhow::ensure!(
                        prev_group == &group,
                        "conflicting proxy group `{gname}` defined in both `{prev_label}` and `{label}`"
                    );
                } else {
                    node_group_sources.insert(gname.clone(), (group.clone(), label.clone()));
                    config.proxy_groups.insert(gname, group);
                }
            }
            if let Some(sub) = parsed.subscription {
                let stem = subscription::node_source_stem(path, &source.path, source.kind);
                node_subscriptions.push(subscription::NodeFileSubscription {
                    path: source.path.clone(),
                    name: stem.clone(),
                    settings: sub,
                });
                if !source_tags.is_empty() {
                    pending_node_sub_groups.push((stem, source_tags));
                }
            }
            node_sources.push(source);
        }
        let inline_label = path.display().to_string();
        for mut outbound in std::mem::take(&mut config.outbounds) {
            outbound.resolve_relative_paths(&abs_core_dir);
            merged_sourced.push((outbound, inline_label.clone()));
        }

        let mut manual_tags = std::collections::HashSet::with_capacity(merged_sourced.len());
        let mut manual_sources_by_tag: HashMap<&str, &str> =
            HashMap::with_capacity(merged_sourced.len());
        for (outbound, label) in &merged_sourced {
            let tag = outbound.tag();
            if let Some(previous) = manual_sources_by_tag.insert(tag, label.as_str()) {
                bail!("duplicate outbound tag `{tag}` defined in both `{previous}` and `{label}`");
            }
            if astra_model::groups::reserved(tag) {
                bail!(
                    "{tag} is reserved for a built-in proxy group; rename the outbound node in `{label}`"
                );
            }
            manual_tags.insert(tag.to_owned());
        }

        subscription::apply_overlay(&mut config, &manual_tags, &mut merged_sourced, overlay)?;

        for (stem, source_tags) in pending_node_sub_groups {
            let tag_set: std::collections::HashSet<&str> =
                source_tags.iter().map(String::as_str).collect();
            let already_grouped = config.proxy_groups.iter().any(|(gname, group)| {
                group
                    .members
                    .iter()
                    .any(|m| tag_set.contains(m.as_str()))
                    || (gname != "PROXY"
                        && ((group.include_all
                            && group.filter.is_none()
                            && group.exclude_filter.is_none())
                            || group.subscription.as_deref() == Some(stem.as_str())))
            });
            let referenced_as_group = !astra_model::groups::reserved(&stem)
                && !manual_tags.contains(&stem)
                && !config.proxy_groups.contains_key(&stem)
                && config
                    .proxy_groups
                    .values()
                    .any(|group| group.members.iter().any(|m| m == &stem));
            if !already_grouped || referenced_as_group {
                let group_name =
                    subscription::unique_group_name(&stem, &manual_tags, &config.proxy_groups);
                config.proxy_groups.insert(
                    group_name,
                    astra_model::groups::Group {
                        mode: astra_model::groups::Mode::Select,
                        members: source_tags,
                        include_in_proxy: true,
                        ..Default::default()
                    },
                );
            }
        }

        config.outbounds = merged_sourced.iter().map(|(ob, _)| ob.clone()).collect();
        let tags: std::collections::HashSet<String> = config
            .outbounds
            .iter()
            .map(|o| o.tag().to_owned())
            .collect();
        astra_model::groups::ensure_default(&mut config.proxy_groups, &tags)
            .map_err(anyhow::Error::msg)?;
        config.proxy_groups =
            astra_model::groups::expand(&config.proxy_groups, &tags).map_err(anyhow::Error::msg)?;

        let routing_path = astra_model::config::routing::routing_path_for(path);
        let (routing_text, routing_config) = if config.needs_routing() {
            let routing_text = match routing_override {
                RoutingOverride::Text(Some(text)) => {
                    anyhow::ensure!(
                        text.len() <= astra_model::config::DOCUMENT_LIMIT,
                        "Routing configuration exceeds {} bytes",
                        astra_model::config::DOCUMENT_LIMIT
                    );
                    text
                }
                RoutingOverride::Text(None) => {
                    bail!("routing configuration (<name>.routing.toml) is required");
                }
                RoutingOverride::Disk => read_bounded_file(
                    &routing_path,
                    astra_model::config::DOCUMENT_LIMIT,
                    "routing configuration",
                )?,
            };
            let routing_config: astra_model::config::routing::RoutingConfig =
                toml::from_str(&routing_text).with_context(|| {
                    format!("parse routing configuration {}", routing_path.display())
                })?;
            (routing_text, Some(Arc::new(routing_config)))
        } else {
            if let RoutingOverride::Text(Some(routing_text)) = routing_override {
                anyhow::ensure!(
                    routing_text.len() <= astra_model::config::DOCUMENT_LIMIT,
                    "Routing configuration exceeds {} bytes",
                    astra_model::config::DOCUMENT_LIMIT
                );
                let routing_config: astra_model::config::routing::RoutingConfig =
                    toml::from_str(&routing_text).with_context(|| {
                        format!("parse routing configuration {}", routing_path.display())
                    })?;
                routing_config.validate_structure()?;
                routing_config.validate_actions(&config.outbounds, &config.proxy_groups)?;
            }
            (String::new(), None)
        };

        let sourced_refs: Vec<config::SourcedOutbound<'_>> = merged_sourced
            .iter()
            .map(|(outbound, label)| config::SourcedOutbound {
                outbound,
                source_label: label.as_str(),
            })
            .collect();
        let outbounds = Arc::new(ProxyConfigExt::validate_resolved_with_routing(
            &config,
            &sourced_refs,
            routing_config.as_deref(),
        )?);
        let native = Arc::new(native::compile(
            &config.outbounds,
            path.parent().context("configuration has no parent")?,
        )?);
        // Multiplexed QUIC/TLS clients must never share a socket across bindings.
        let chain_base = path
            .parent()
            .context("configuration has no parent")?
            .to_owned();
        let native_interfaces = Arc::new(moka::sync::Cache::new(32));
        for interface in config
            .proxy_groups
            .values()
            .filter_map(|group| group.interface.as_ref())
        {
            if !native_interfaces.contains_key(interface) {
                let subset = reachable_outbounds_for_interface(interface, &config, &outbounds);
                native_interfaces.insert(
                    interface.clone(),
                    Arc::new(native::compile(&subset, &chain_base)?),
                );
            }
        }
        let proxy_domains: Arc<std::collections::HashSet<String>> = Arc::new(
            config
                .outbounds
                .iter()
                .filter_map(|node| {
                    let server = match node {
                        OutboundConfig::Native { config, .. } => {
                            return Some(config.server.trim_end_matches('.').to_ascii_lowercase())
                        }
                        OutboundConfig::Socks5 { server, .. }
                        | OutboundConfig::Http { server, .. } => server,
                    };
                    url::Url::parse(&format!("tcp://{server}"))
                        .ok()?
                        .host_str()
                        .map(|host| host.trim_end_matches('.').to_ascii_lowercase())
                })
                .collect(),
        );
        if let Some(dns) = &mut dns {
            exclude_dns_domains(dns, &proxy_domains, &config, &node_subscriptions);
        }
        let rules = match reuse_rules {
            Some(rules) => rules,
            None if staged_rules => Arc::new(routing::Rules::new_staged(
                &config,
                routing_config.as_deref(),
                &routing_path,
            )?),
            None => Arc::new(routing::Rules::new(
                &config,
                routing_config.as_deref(),
                &routing_path,
            )?),
        };
        Ok(Self {
            runtime_chains: Default::default(),
            source_text,
            node_sources,
            node_subscriptions,
            routing_text,
            base_system_proxy,
            base_tun,
            base_egress,
            subscription_cache: None,
            cache: routing::decision_cache(config.decision_cache_ttl_secs),
            routing: Arc::new(RoutingContext {
                metrics: Arc::default(),
                overrides: Arc::default(),
                egress_signal: EgressSignal::default(),
                direct_routes: Arc::default(),
                lookup_dns: crate::dns::lookup_resolver(dns.is_some(), config.dns.as_ref())?,
                proxy_domains,
                dns,
                groups: proxy::groups::Groups::new(&config)?,
                rules,
                udp_permits: Arc::new(limit::Limit::new(config.max_udp_flows)),
                permits: Arc::new(limit::Limit::new(config.max_connections)),
                route_leases: vec![],
                routing_config,
                config,
                outbounds,
                chain_base,
                chain_cache: moka::sync::Cache::new(128),
                native,
                native_interfaces,
            }),
        })
    }

    /// Build a candidate `App` for mode switches (`SystemProxy`, `Tun`, `SetModes`)
    /// without re-reading disk configs or recompiling rules/GeoIP/GeoSite/native adapters.
    pub(crate) fn clone_for_mode_switch(
        &self,
        next: &astra_model::runtime::Overrides,
    ) -> Result<Self> {
        let mut config = self.config.clone();
        config.system_proxy = self.base_system_proxy.clone();
        config.tun = self.base_tun.clone();
        config.egress = self.base_egress.clone();
        let mut dns = config
            .dns
            .clone()
            .filter(|dns| dns.enable)
            .map(astra_dns::Resolver::new)
            .transpose()?;
        if let Some(dns) = &mut dns {
            exclude_dns_domains(dns, &self.proxy_domains, &config, &self.node_subscriptions);
        }
        let mut candidate = Self {
            source_text: self.source_text.clone(),
            node_sources: self.node_sources.clone(),
            node_subscriptions: self.node_subscriptions.clone(),
            routing_text: self.routing_text.clone(),
            base_system_proxy: self.base_system_proxy.clone(),
            base_tun: self.base_tun.clone(),
            base_egress: self.base_egress.clone(),
            subscription_cache: self.subscription_cache.clone(),
            runtime_chains: self.runtime_chains.clone(),
            cache: self.cache.clone(),
            routing: Arc::new(RoutingContext {
                metrics: self.metrics.clone(),
                overrides: self.overrides.clone(),
                egress_signal: EgressSignal::default(),
                direct_routes: self.direct_routes.clone(),
                lookup_dns: crate::dns::lookup_resolver(dns.is_some(), config.dns.as_ref())?,
                proxy_domains: self.proxy_domains.clone(),
                dns,
                groups: proxy::groups::Groups::new(&config)?,
                rules: self.rules.clone(),
                udp_permits: self.udp_permits.clone(),
                permits: self.permits.clone(),
                route_leases: vec![],
                routing_config: self.routing_config.clone(),
                config,
                outbounds: self.outbounds.clone(),
                chain_base: self.chain_base.clone(),
                chain_cache: self.chain_cache.clone(),
                native: self.native.clone(),
                native_interfaces: self.native_interfaces.clone(),
            }),
        };
        candidate.apply_runtime_modes(next)?;
        if candidate.config.system_proxy.is_some() {
            crate::mode_config::system_proxy_address(&candidate.config)?;
        }
        Ok(candidate)
    }
}

#[derive(serde::Deserialize)]
struct ProbeServeInput {
    config: String,
    #[serde(default)]
    node_files: Option<Vec<astra_model::control::ConfigFileSnapshot>>,
    #[serde(default)]
    routing_text: Option<String>,
}

#[derive(serde::Deserialize)]
struct DiagnosticRequestInput {
    config: String,
    targets: Option<Vec<String>>,
    list_targets: bool,
    #[serde(default)]
    node_files: Option<Vec<astra_model::control::ConfigFileSnapshot>>,
    #[serde(default)]
    routing_text: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BundleCheckInput {
    #[serde(default)]
    core: Option<String>,
    #[serde(default)]
    routing: Option<String>,
    #[serde(default)]
    nodes: Vec<BundleNodeCheckInput>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BundleNodeCheckInput {
    path: std::path::PathBuf,
    #[serde(default)]
    text: Option<String>,
}

fn reachable_outbounds_for_interface(
    interface: &str,
    config: &ProxyConfig,
    outbounds: &HashMap<String, OutboundConfig>,
) -> Vec<OutboundConfig> {
    let mut visited_groups = std::collections::HashSet::new();
    let mut visited_tags = std::collections::HashSet::new();
    let mut queue: Vec<&str> = config
        .proxy_groups
        .iter()
        .filter_map(|(name, group)| {
            (group.interface.as_deref() == Some(interface)).then_some(name.as_str())
        })
        .collect();
    while let Some(name) = queue.pop() {
        if let Some(group) = config.proxy_groups.get(name) {
            if visited_groups.insert(name) {
                for member in &group.members {
                    queue.push(member.as_str());
                }
                if let Some(selected) = group.selected.as_deref() {
                    queue.push(selected);
                }
            }
        } else if let Some(outbound) = outbounds.get(name) {
            if visited_tags.insert(name) {
                if let Some(hop) = outbound.dialer_proxy() {
                    queue.push(hop);
                }
            }
        }
    }
    config
        .outbounds
        .iter()
        .filter(|ob| visited_tags.contains(ob.tag()))
        .cloned()
        .collect()
}

fn check_nodes_from_str(
    core_path: &std::path::Path,
    node_file: Option<&std::path::Path>,
    nodes_text: String,
) -> Result<App> {
    let core_path = std::path::absolute(core_path)?;
    anyhow::ensure!(
        nodes_text.len() <= astra_model::config::NODES_DOCUMENT_LIMIT,
        "Nodes configuration exceeds {} MiB",
        astra_model::config::NODES_DOCUMENT_LIMIT / (1024 * 1024)
    );
    let core_text = read_bounded_file(
        &core_path,
        astra_model::config::DOCUMENT_LIMIT,
        "configuration",
    )?;
    let (table, _) = astra_platform::config_migration::core_table_for_host(&core_text)?;
    let config: ProxyConfig = table.try_into()?;
    let core_dir = core_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let companion_path = astra_model::config::nodes::nodes_path_for(&core_path);
    let target_path = if let Some(raw_target) = node_file {
        let companion_norm = normalize_path_for_match(&companion_path);
        let declared: Vec<std::path::PathBuf> = config
            .node_files
            .iter()
            .map(|entry| normalize_path_for_match(&astra_model::config::resolve(core_dir, entry)))
            .collect();
        let cwd_norm = normalize_path_for_match(&std::path::absolute(raw_target)?);
        let rel_norm = normalize_path_for_match(&core_dir.join(raw_target));
        if cwd_norm == companion_norm || declared.contains(&cwd_norm) {
            cwd_norm
        } else if !raw_target.is_absolute()
            && (rel_norm == companion_norm || declared.contains(&rel_norm))
        {
            rel_norm
        } else {
            bail!(
                "node file {} is not declared in node_files of {}",
                raw_target.display(),
                core_path.display()
            );
        }
    } else {
        companion_path
    };
    App::from_bundle(
        &core_path,
        core_text,
        NodeOverrides::Bundle(vec![BundleNodeOverride {
            path: target_path,
            text: Some(nodes_text),
        }]),
        RoutingOverride::Disk,
        None,
    )
}

fn check_bundle_from_str(core_path: &std::path::Path, json_input: &str) -> Result<App> {
    let core_path = std::path::absolute(core_path)?;
    let input: BundleCheckInput =
        serde_json::from_str(json_input).context("parse bundle validation JSON")?;
    let core_text = match input.core {
        Some(text) => {
            anyhow::ensure!(
                text.len() <= astra_model::config::DOCUMENT_LIMIT,
                "Configuration exceeds {} bytes",
                astra_model::config::DOCUMENT_LIMIT
            );
            text
        }
        None => read_bounded_file(
            &core_path,
            astra_model::config::DOCUMENT_LIMIT,
            "configuration",
        )?,
    };
    let routing_override = match input.routing {
        Some(text) => {
            anyhow::ensure!(
                text.len() <= astra_model::config::DOCUMENT_LIMIT,
                "Routing configuration exceeds {} bytes",
                astra_model::config::DOCUMENT_LIMIT
            );
            RoutingOverride::Text(Some(text))
        }
        None => RoutingOverride::Disk,
    };
    let core_dir = core_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let mut seen = std::collections::HashSet::with_capacity(input.nodes.len());
    let mut node_overrides = Vec::with_capacity(input.nodes.len());
    for entry in input.nodes {
        let resolved = if entry.path.is_absolute() {
            entry.path
        } else {
            core_dir.join(&entry.path)
        };
        let norm = normalize_path_for_match(&resolved);
        anyhow::ensure!(
            seen.insert(norm.clone()),
            "duplicate node path in bundle: {}",
            resolved.display()
        );
        if let Some(text) = &entry.text {
            anyhow::ensure!(
                text.len() <= astra_model::config::NODES_DOCUMENT_LIMIT,
                "Node configuration {} exceeds {} MiB",
                resolved.display(),
                astra_model::config::NODES_DOCUMENT_LIMIT / (1024 * 1024)
            );
        }
        node_overrides.push(BundleNodeOverride {
            path: norm,
            text: entry.text,
        });
    }
    App::from_bundle(
        &core_path,
        core_text,
        NodeOverrides::Bundle(node_overrides),
        routing_override,
        None,
    )
}

pub async fn run() -> Result<()> {
    let elevated_config = platform::privilege::bootstrap()?;
    let mut args = std::env::args().skip(1);
    let first = args.next();
    let first = elevated_config.or(first);
    if first.as_deref() == Some("--probe-serve") {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt};
        let path = std::path::absolute(args.next().context("expected config path")?)?;
        let mut stdin = tokio::io::BufReader::new(tokio::io::stdin());
        let mut line = String::new();
        (&mut stdin)
            .take(astra_ipc::management::v2::MAX_FRAME_BYTES as u64 + 1)
            .read_line(&mut line)
            .await?;
        anyhow::ensure!(line.ends_with('\n'), "Probe configuration exceeds limit");
        let payload: ProbeServeInput = serde_json::from_str(&line)?;
        anyhow::ensure!(
            payload.config.len() <= astra_model::config::DOCUMENT_LIMIT,
            "Configuration exceeds 1 MiB"
        );
        let node_overrides = payload
            .node_files
            .map_or(NodeOverrides::Disk, NodeOverrides::Snapshots);
        let routing_override = payload
            .routing_text
            .map_or(RoutingOverride::Disk, |text| RoutingOverride::Text(Some(text)));
        let app = subscription::cached_app(
            &path,
            App::from_bundle(&path, payload.config, node_overrides, routing_override, None)?,
        );
        diagnostics::serve(&app, stdin, tokio::io::stdout()).await?;
        return Ok(());
    }
    if matches!(
        first.as_deref(),
        Some(
            "--diagnose"
                | "--diagnose-stdin"
                | "--diagnose-request"
                | "--diagnose-stream"
                | "--refresh-subscriptions-stdin"
        )
    ) {
        let path = std::path::absolute(args.next().context("expected config path")?)?;
        let mut request = None;
        let app = if matches!(
            first.as_deref(),
            Some(
                "--diagnose-stdin"
                    | "--diagnose-request"
                    | "--diagnose-stream"
                    | "--refresh-subscriptions-stdin"
            )
        ) {
            use std::io::Read;
            let limit = astra_ipc::management::v2::MAX_FRAME_BYTES;
            let mut input = String::new();
            std::io::stdin()
                .take(limit as u64 + 1)
                .read_to_string(&mut input)?;
            anyhow::ensure!(input.len() <= limit, "Diagnostic request exceeds limit");
            let (text, node_overrides, routing_override) = if matches!(
                first.as_deref(),
                Some("--diagnose-request" | "--diagnose-stream")
            ) {
                let mut payload: DiagnosticRequestInput = serde_json::from_str(&input)?;
                let text = std::mem::take(&mut payload.config);
                let node_overrides = payload
                    .node_files
                    .take()
                    .map_or(NodeOverrides::Disk, NodeOverrides::Snapshots);
                let routing_override = payload
                    .routing_text
                    .take()
                    .map_or(RoutingOverride::Disk, |t| RoutingOverride::Text(Some(t)));
                request = Some(payload);
                (text, node_overrides, routing_override)
            } else if input.trim_start().starts_with('{') {
                let payload: ProbeServeInput = serde_json::from_str(&input)?;
                let node_overrides = payload
                    .node_files
                    .map_or(NodeOverrides::Disk, NodeOverrides::Snapshots);
                let routing_override = payload
                    .routing_text
                    .map_or(RoutingOverride::Disk, |t| RoutingOverride::Text(Some(t)));
                (payload.config, node_overrides, routing_override)
            } else {
                (input, NodeOverrides::Disk, RoutingOverride::Disk)
            };
            anyhow::ensure!(
                text.len() <= astra_model::config::DOCUMENT_LIMIT,
                "Configuration exceeds 1 MiB"
            );
            App::from_bundle(&path, text, node_overrides, routing_override, None)?
        } else {
            App::load(&path)?
        };
        if first.as_deref() == Some("--refresh-subscriptions-stdin") {
            // stdout is the management reply; diagnostics belong on stderr.
            tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .with_ansi(false)
                .with_max_level(tracing::Level::INFO)
                .try_init()
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
            println!("{}", subscription::refresh_once(&path, app).await?);
            return Ok(());
        }
        let app = subscription::cached_app(&path, app);
        if first.as_deref() == Some("--diagnose-stream") {
            use std::io::Write;
            let tags = request
                .and_then(|r| r.targets)
                .unwrap_or_else(|| diagnostics::targets(&app));
            diagnostics::selected_stream(&app, &tags, |event| {
                let mut stdout = std::io::stdout().lock();
                serde_json::to_writer(&mut stdout, &event)?;
                writeln!(stdout)?;
                stdout.flush()?;
                Ok(())
            })
            .await?;
            return Ok(());
        }
        let output = if let Some(request) = request {
            if request.list_targets {
                serde_json::to_string(&diagnostics::targets(&app))?
            } else if let Some(targets) = request.targets {
                serde_json::to_string(&diagnostics::selected(&app, &targets).await?)?
            } else {
                serde_json::to_string(&diagnostics::run(&app).await)?
            }
        } else {
            serde_json::to_string(&diagnostics::run(&app).await)?
        };
        println!("{output}");
        return Ok(());
    }
    let _log = astra_platform::logging::init()?;
    if first.as_deref() == Some("--runtime") {
        use astra_model::runtime::Command;
        use astra_model::runtime::Mode;
        let socket = args
            .next()
            .context("--runtime requires a core management socket")?;
        let command = match args.next().as_deref().unwrap_or("snapshot") {
            "snapshot" => Command::Snapshot,
            "mode" => Command::SetMode(match args.next().as_deref() {
                Some("rule") => Mode::Rule,
                Some("global") => Mode::Global,
                Some("direct") => Mode::Direct,
                _ => bail!("mode requires rule, global or direct"),
            }),
            "select" => Command::Select {
                group: args.next().context("select requires group")?,
                member: args.next().context("select requires member")?,
            },
            "chain" => Command::SetChain {
                group: args
                    .next()
                    .context("chain requires a group and ordered hops")?,
                members: Some(args.by_ref().collect()),
            },
            "chain-clear" => Command::SetChain {
                group: args.next().context("chain-clear requires a group")?,
                members: None,
            },
            "test" => Command::TestGroup(args.next().context("test requires group")?),
            "close-all" => Command::Disconnect(None),
            "close" => Command::Disconnect(Some(
                args.next()
                    .context("close requires connection ID")?
                    .parse()?,
            )),
            "system-proxy" => Command::SystemProxy(match args.next().as_deref() {
                Some("on") => true,
                Some("off") => false,
                _ => bail!("system-proxy requires on or off"),
            }),
            "tun" => Command::Tun(match args.next().as_deref() {
                Some("on") => true,
                Some("off") => false,
                _ => bail!("tun requires on or off"),
            }),
            "allow-lan" => Command::AllowLan(match args.next().as_deref() {
                Some("on") => true,
                Some("off") => false,
                _ => bail!("allow-lan requires on or off"),
            }),
            "reset" => Command::Reset,
            _ => bail!("unknown runtime command"),
        };
        anyhow::ensure!(args.next().is_none(), "unexpected runtime argument");
        println!(
            "{}",
            serde_json::to_string_pretty(
                &astra_ipc::control::runtime(std::path::Path::new(&socket), command).await?
            )?
        );
        return Ok(());
    }
    if first.as_deref() == Some("--configure-egress") {
        let path = std::fs::canonicalize(args.next().context("expected config path")?)?;
        let mut app = App::load(&path)?;
        let tun = app.config.tun.clone();
        egress::prepare_egress(&mut app.config.egress, tun.as_ref())?;
        egress::cache_egress(&path, &app.config.egress, tun.is_some())?;
        println!(
            "Egress interface: {}",
            app.config
                .egress
                .effective_interface(tun.is_some())
                .unwrap_or("system")
        );
        return Ok(());
    }
    if first.as_deref() == Some("--stop") {
        let socket = args.next().context("expected management socket")?;
        astra_ipc::control::request(
            std::path::Path::new(&socket),
            astra_model::control::Command::Stop,
        )
        .await?;
        return Ok(());
    }
    if first.as_deref() == Some("--restore-system-proxy") {
        system_proxy::recover(std::path::Path::new(
            &args.next().context("expected recovery file path")?,
        ))?;
        return Ok(());
    }
    if first.as_deref() == Some("--update-subscriptions") {
        let socket = args.next().context("expected management socket")?;
        astra_ipc::control::request(
            std::path::Path::new(&socket),
            astra_model::control::Command::UpdateSubscriptions,
        )
        .await?;
        println!("Subscription update scheduled");
        return Ok(());
    }
    if matches!(first.as_deref(), Some("--reload" | "--switch")) {
        let socket = args.next().context("expected management socket")?;
        let path = if first.as_deref() == Some("--switch") {
            Some(std::fs::canonicalize(
                args.next().context("expected config path")?,
            )?)
        } else {
            None
        };
        astra_ipc::control::request(
            std::path::Path::new(&socket),
            astra_model::control::Command::Reload { path },
        )
        .await?;
        return Ok(());
    }
    if first.as_deref() == Some("--check-stdin") {
        use std::io::Read;
        let path = std::path::absolute(std::path::Path::new(
            &args
                .next()
                .context("--check-stdin requires the configuration path")?,
        ))?;
        let mut text = String::new();
        std::io::stdin()
            .take(astra_model::config::DOCUMENT_LIMIT as u64 + 1)
            .read_to_string(&mut text)?;
        anyhow::ensure!(
            text.len() <= astra_model::config::DOCUMENT_LIMIT,
            "Configuration exceeds 1 MiB"
        );
        App::from_bundle(&path, text, NodeOverrides::Disk, RoutingOverride::Disk, None)?;
        return Ok(());
    }
    if first.as_deref() == Some("--check-routing-stdin") {
        use std::io::Read;
        let core_path = std::path::absolute(std::path::Path::new(
            &args
                .next()
                .context("--check-routing-stdin requires the configuration path")?,
        ))?;
        let core_text = read_bounded_file(
            &core_path,
            astra_model::config::DOCUMENT_LIMIT,
            "configuration",
        )?;
        let mut routing_text = String::new();
        std::io::stdin()
            .take(astra_model::config::DOCUMENT_LIMIT as u64 + 1)
            .read_to_string(&mut routing_text)?;
        anyhow::ensure!(
            routing_text.len() <= astra_model::config::DOCUMENT_LIMIT,
            "Routing configuration exceeds 1 MiB"
        );
        App::from_bundle(
            &core_path,
            core_text,
            NodeOverrides::Disk,
            RoutingOverride::Text(Some(routing_text)),
            None,
        )?;
        return Ok(());
    }
    if first.as_deref() == Some("--check-nodes-stdin") {
        use std::io::Read;
        let core_arg = args
            .next()
            .context("--check-nodes-stdin requires the configuration path")?;
        let mut node_file: Option<std::path::PathBuf> = None;
        while let Some(flag) = args.next() {
            if flag == "--node-file" && node_file.is_none() {
                node_file = Some(std::path::PathBuf::from(
                    args.next().context("--node-file requires a path")?,
                ));
            } else {
                bail!("unexpected --check-nodes-stdin argument: {flag}");
            }
        }
        let mut nodes_text = String::new();
        std::io::stdin()
            .take(astra_model::config::NODES_DOCUMENT_LIMIT as u64 + 1)
            .read_to_string(&mut nodes_text)?;
        check_nodes_from_str(
            std::path::Path::new(&core_arg),
            node_file.as_deref(),
            nodes_text,
        )?;
        return Ok(());
    }
    if first.as_deref() == Some("--check-bundle-stdin") {
        use std::io::Read;
        let core_arg = args
            .next()
            .context("--check-bundle-stdin requires the configuration path")?;
        anyhow::ensure!(
            args.next().is_none(),
            "unexpected --check-bundle-stdin argument"
        );
        let limit = astra_ipc::management::v2::MAX_FRAME_BYTES;
        let mut input = String::new();
        std::io::stdin()
            .take(limit as u64 + 1)
            .read_to_string(&mut input)?;
        anyhow::ensure!(input.len() <= limit, "Bundle validation input exceeds limit");
        check_bundle_from_str(std::path::Path::new(&core_arg), &input)?;
        return Ok(());
    }
    let check = first.as_deref() == Some("--check");
    let path =
        if check { args.next() } else { first }.unwrap_or_else(|| "configs/core.toml".to_owned());
    let app = if check {
        App::load(std::path::Path::new(&path))?
    } else {
        App::load_staged(std::path::Path::new(&path))?
    };
    if check {
        return Ok(());
    }
    if platform::privilege::delegate(
        std::path::Path::new(&path),
        astra_platform::runtime::load_overrides(std::path::Path::new(&path))?.tun == Some(true),
    )
    .await?
    {
        return Ok(());
    }
    runtime::run(std::fs::canonicalize(path)?, app).await
}

#[cfg(test)]
#[path = "test/lib_recapture_test.rs"]
mod recapture_tests;

#[cfg(test)]
#[path = "test/chain_test.rs"]
mod chain_tests;

#[cfg(test)]
mod mode_switch_tests {
    use super::*;
    use astra_model::runtime::{Command, Mode, Overrides};

    #[test]
    fn clone_for_mode_switch_shares_heavy_resources_and_restores_base_modes() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("core.toml");
        let routing_path = astra_model::config::routing::routing_path_for(&config_path);
        let source = r#"socks5_listen = '127.0.0.1:1080'
[dns]
enable = true
fake_ip = true
fake_ip_range = '198.18.0.0/15'
listen = []
[[outbounds]]
kind = 'socks5'
tag = 'edge'
server = '127.0.0.1:1081'
[proxy_groups.PROXY]
members = ['edge']
[tun]
mtu = 1400
"#;
        std::fs::write(&config_path, source).unwrap();
        std::fs::write(
            &routing_path,
            "default_action = 'proxy:PROXY'\ndirect_local = false\n",
        )
        .unwrap();
        let app = App::load(&config_path).unwrap();
        assert_eq!(app.base_tun.as_ref().map(|t| t.mtu), Some(1400));
        assert!(app.base_system_proxy.is_none());

        let sp_only = Overrides {
            mode: Mode::Rule,
            system_proxy: Some(true),
            tun: Some(false),
            ..Default::default()
        };
        let c1 = app.clone_for_mode_switch(&sp_only).unwrap();
        assert!(c1.config.system_proxy.is_some());
        assert!(c1.config.tun.is_none());
        assert!(Arc::ptr_eq(&app.rules, &c1.rules));
        assert!(Arc::ptr_eq(&app.outbounds, &c1.outbounds));
        assert!(Arc::ptr_eq(&app.native, &c1.native));
        assert!(Arc::ptr_eq(&app.native_interfaces, &c1.native_interfaces));
        assert!(Arc::ptr_eq(&app.proxy_domains, &c1.proxy_domains));
        assert!(Arc::ptr_eq(
            app.routing_config.as_ref().unwrap(),
            c1.routing_config.as_ref().unwrap()
        ));

        let tun_only = Overrides {
            mode: Mode::Rule,
            system_proxy: Some(false),
            tun: Some(true),
            ..Default::default()
        };
        let c2 = c1.clone_for_mode_switch(&tun_only).unwrap();
        assert!(c2.config.system_proxy.is_none());
        let tun = c2.config.tun.as_ref().unwrap();
        assert_eq!(tun.mtu, 1400);
        assert!(tun.routes.iter().any(|r| r == "198.18.0.0/15"));
        assert!(Arc::ptr_eq(&app.rules, &c2.rules));
    }

    #[test]
    fn clone_for_mode_switch_validates_system_proxy_listener() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("core.toml");
        let routing_path = astra_model::config::routing::routing_path_for(&config_path);
        std::fs::write(&config_path, "[tun]\nmtu = 1500\n").unwrap();
        std::fs::write(&routing_path, "default_action = 'direct'\n").unwrap();
        let app = App::load(&config_path).unwrap();
        let invalid = Overrides {
            system_proxy: Some(true),
            tun: Some(false),
            ..Default::default()
        };
        assert!(app.clone_for_mode_switch(&invalid).is_err());
    }

    #[test]
    fn set_modes_command_serializes_and_deserializes() {
        let cmd = Command::SetModes {
            system_proxy: Some(false),
            tun: Some(true),
        };
        let text = serde_json::to_string(&cmd).unwrap();
        let decoded: Command = serde_json::from_str(&text).unwrap();
        assert!(matches!(
            decoded,
            Command::SetModes {
                system_proxy: Some(false),
                tun: Some(true)
            }
        ));
    }
}

#[cfg(test)]
mod multi_source_tests {
    use super::*;
    use astra_model::control::ConfigFileSnapshot;

    #[test]
    fn multi_source_merge_order_snapshot_and_bundle_digest() {
        let dir = tempfile::tempdir().unwrap();
        let nodes_dir = dir.path().join("nodes");
        std::fs::create_dir(&nodes_dir).unwrap();
        let core_path = dir.path().join("core.toml");
        let companion_path = astra_model::config::nodes::nodes_path_for(&core_path);
        let routing_path = astra_model::config::routing::routing_path_for(&core_path);
        let ext_a = nodes_dir.join("a.toml");
        let ext_b = nodes_dir.join("b.toml");

        let ext_a_text = "[[outbounds]]\ntag = 'ext-a'\nkind = 'socks5'\nserver = '127.0.0.1:2001'\n";
        let ext_b_text = "[[outbounds]]\ntag = 'ext-b'\nkind = 'socks5'\nserver = '127.0.0.1:2002'\n";
        let companion_text = "[[outbounds]]\ntag = 'comp'\nkind = 'socks5'\nserver = '127.0.0.1:2003'\n";
        let core_text = r#"socks5_listen = '127.0.0.1:1080'
node_files = ['nodes/a.toml', 'nodes/b.toml']
[[outbounds]]
tag = 'inline'
kind = 'socks5'
server = '127.0.0.1:2004'
[proxy_groups.PROXY]
mode = 'select'
include_all = true
"#;
        let routing_text = "default_action = 'proxy:PROXY'\n";

        std::fs::write(&ext_a, ext_a_text).unwrap();
        std::fs::write(&ext_b, ext_b_text).unwrap();
        std::fs::write(&companion_path, companion_text).unwrap();
        std::fs::write(&core_path, core_text).unwrap();
        std::fs::write(&routing_path, routing_text).unwrap();

        let app = App::load(&core_path).unwrap();
        let merged_tags: Vec<&str> = app.config.outbounds.iter().map(|o| o.tag()).collect();
        assert_eq!(merged_tags, vec!["ext-a", "ext-b", "comp", "inline"]);
        assert_eq!(app.source_text, core_text);
        assert_eq!(app.routing_text, routing_text);

        let snapshots = app.node_file_snapshots();
        assert_eq!(
            snapshots,
            vec![
                ConfigFileSnapshot {
                    path: std::fs::canonicalize(&ext_a).unwrap(),
                    text: ext_a_text.into(),
                },
                ConfigFileSnapshot {
                    path: std::fs::canonicalize(&ext_b).unwrap(),
                    text: ext_b_text.into(),
                },
                ConfigFileSnapshot {
                    path: std::fs::canonicalize(&companion_path).unwrap(),
                    text: companion_text.into(),
                },
            ]
        );
        assert_eq!(
            app.config.proxy_groups["PROXY"].members,
            vec!["comp", "ext-a", "ext-b", "inline"]
        );

        let digest = astra_ipc::control::bundle_config_digest(
            &app.source_text,
            &snapshots,
            Some(&app.routing_text),
        );
        let changed_digest = astra_ipc::control::bundle_config_digest(
            &app.source_text,
            &[snapshots[0].clone()],
            Some(&app.routing_text),
        );
        assert_ne!(digest, changed_digest);
    }

    #[test]
    fn multi_source_rejects_duplicates_companion_in_node_files_and_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let core_path = dir.path().join("core.toml");
        let companion_path = astra_model::config::nodes::nodes_path_for(&core_path);
        let routing_path = astra_model::config::routing::routing_path_for(&core_path);
        let ext_path = dir.path().join("extra.toml");

        std::fs::write(&routing_path, "default_action = 'direct'\n").unwrap();
        std::fs::write(
            &ext_path,
            "[[outbounds]]\ntag = 'dup'\nkind = 'socks5'\nserver = '127.0.0.1:2001'\n",
        )
        .unwrap();
        std::fs::write(
            &companion_path,
            "[[outbounds]]\ntag = 'dup'\nkind = 'socks5'\nserver = '127.0.0.1:2002'\n",
        )
        .unwrap();
        std::fs::write(
            &core_path,
            "socks5_listen = '127.0.0.1:1080'\nnode_files = ['extra.toml']\n",
        )
        .unwrap();

        let err = App::load(&core_path).err().unwrap();
        let msg = format!("{err:#}");
        assert!(msg.contains("duplicate outbound tag `dup`"), "{msg}");
        assert!(msg.contains("extra.toml"), "{msg}");
        assert!(msg.contains("core.nodes.toml"), "{msg}");

        // Companion listed in node_files must be rejected loudly.
        std::fs::write(
            &core_path,
            "socks5_listen = '127.0.0.1:1080'\nnode_files = ['core.nodes.toml']\n",
        )
        .unwrap();
        let err = App::load(&core_path).err().unwrap();
        assert!(
            format!("{err:#}").contains("companion .nodes.toml is loaded automatically"),
            "{err:#}"
        );

        // Duplicate canonical paths in node_files must be rejected.
        std::fs::write(
            &core_path,
            "socks5_listen = '127.0.0.1:1080'\nnode_files = ['extra.toml', './extra.toml']\n",
        )
        .unwrap();
        let err = App::load(&core_path).err().unwrap();
        assert!(
            format!("{err:#}").contains("duplicate node_files path"),
            "{err:#}"
        );

        // Missing node_files entry must fail loud.
        std::fs::write(
            &core_path,
            "socks5_listen = '127.0.0.1:1080'\nnode_files = ['missing.toml']\n",
        )
        .unwrap();
        assert!(App::load(&core_path).is_err());
    }

    #[test]
    fn multi_source_resolves_ca_file_relative_to_defining_directory() {
        let dir = tempfile::tempdir().unwrap();
        let nodes_dir = dir.path().join("nodes").join("nested");
        std::fs::create_dir_all(&nodes_dir).unwrap();
        let ca_path = nodes_dir.join("ca.pem");
        let cert = rcgen::generate_simple_self_signed(["example.com".to_owned()]).unwrap();
        std::fs::write(&ca_path, cert.cert.pem()).unwrap();

        let ext_path = nodes_dir.join("ext.toml");
        std::fs::write(
            &ext_path,
            r#"[[outbounds]]
tag = 'ext-tls'
kind = 'native'
[outbounds.config]
protocol = 'vless'
server = '127.0.0.1'
port = 443
uuid = '11111111-1111-1111-1111-111111111111'
[outbounds.config.tls]
server_name = 'example.com'
ca_file = 'ca.pem'
"#,
        )
        .unwrap();

        let core_path = dir.path().join("core.toml");
        let routing_path = astra_model::config::routing::routing_path_for(&core_path);
        std::fs::write(
            &core_path,
            "socks5_listen = '127.0.0.1:1080'\nnode_files = ['nodes/nested/ext.toml']\n",
        )
        .unwrap();
        std::fs::write(&routing_path, "default_action = 'proxy:ext-tls'\n").unwrap();

        let app = App::load(&core_path).unwrap();
        let OutboundConfig::Native { config, .. } = &app.outbounds["ext-tls"] else {
            panic!("expected native outbound");
        };
        assert_eq!(
            config.tls.as_ref().unwrap().ca_file.as_deref(),
            Some(std::fs::canonicalize(&ca_path).unwrap().to_string_lossy().as_ref())
        );
    }

    #[test]
    fn check_nodes_stdin_and_check_bundle_stdin_validate_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        let nodes_dir = dir.path().join("nodes");
        std::fs::create_dir(&nodes_dir).unwrap();
        let core_path = dir.path().join("core.toml");
        let ext_path = nodes_dir.join("ext.toml");
        let routing_path = astra_model::config::routing::routing_path_for(&core_path);

        std::fs::write(
            &ext_path,
            "[[outbounds]]\ntag = 'ext-node'\nkind = 'socks5'\nserver = '127.0.0.1:2001'\n",
        )
        .unwrap();
        std::fs::write(
            &core_path,
            "socks5_listen = '127.0.0.1:1080'\nnode_files = ['nodes/ext.toml']\n",
        )
        .unwrap();
        std::fs::write(&routing_path, "default_action = 'proxy:comp-node'\n").unwrap();

        // Companion .nodes.toml doesn't exist yet on disk; --check-nodes-stdin validates candidate!
        let app = check_nodes_from_str(
            &core_path,
            None,
            "[[outbounds]]\ntag = 'comp-node'\nkind = 'socks5'\nserver = '127.0.0.1:2002'\n".into(),
        )
        .unwrap();
        assert!(app.outbounds.contains_key("comp-node"));
        assert!(app.outbounds.contains_key("ext-node"));

        // Duplicate tag against ext.toml is rejected.
        assert!(check_nodes_from_str(
            &core_path,
            None,
            "[[outbounds]]\ntag = 'ext-node'\nkind = 'socks5'\nserver = '127.0.0.1:2002'\n".into(),
        )
        .is_err());

        // --node-file targeting declared external file works, undeclared fails.
        let ext_candidate =
            "[[outbounds]]\ntag = 'ext-node'\nkind = 'socks5'\nserver = '127.0.0.1:2999'\n";
        assert!(check_nodes_from_str(
            &core_path,
            Some(std::path::Path::new("nodes/ext.toml")),
            ext_candidate.into(),
        )
        .is_err()); // fails because routing requires comp-node which isn't on disk yet
        std::fs::write(
            &astra_model::config::nodes::nodes_path_for(&core_path),
            "[[outbounds]]\ntag = 'comp-node'\nkind = 'socks5'\nserver = '127.0.0.1:2002'\n",
        )
        .unwrap();
        assert!(check_nodes_from_str(
            &core_path,
            Some(std::path::Path::new("nodes/ext.toml")),
            ext_candidate.into(),
        )
        .is_ok());
        assert!(check_nodes_from_str(
            &core_path,
            Some(std::path::Path::new("undeclared.toml")),
            ext_candidate.into(),
        )
        .is_err());

        // --check-bundle-stdin validates atomic multi-file changes & simulated deletion (text: null).
        let bundle_ok = serde_json::json!({
            "core": "socks5_listen = '127.0.0.1:1080'\nnode_files = ['nodes/new.toml']\n",
            "routing": "default_action = 'proxy:new-node'\n",
            "nodes": [
                { "path": "nodes/new.toml", "text": "[[outbounds]]\ntag = 'new-node'\nkind = 'socks5'\nserver = '127.0.0.1:3001'\n" },
                { "path": "core.nodes.toml", "text": null }
            ]
        });
        let bundled = check_bundle_from_str(&core_path, &bundle_ok.to_string()).unwrap();
        assert!(bundled.outbounds.contains_key("new-node"));
        assert!(!bundled.outbounds.contains_key("comp-node"));

        // Simulated deletion of a file still declared in node_files must fail.
        let bundle_missing = serde_json::json!({
            "nodes": [
                { "path": "nodes/ext.toml", "text": null }
            ]
        });
        assert!(check_bundle_from_str(&core_path, &bundle_missing.to_string()).is_err());
    }

    #[test]
    fn snapshot_overrides_avoid_disk_races() {
        let dir = tempfile::tempdir().unwrap();
        let core_path = dir.path().join("core.toml");
        let companion_path = astra_model::config::nodes::nodes_path_for(&core_path);
        let core_text = "socks5_listen = '127.0.0.1:1080'\n";
        let companion_text =
            "[[outbounds]]\ntag = 'live-node'\nkind = 'socks5'\nserver = '127.0.0.1:4001'\n";
        // Neither core.toml nor companion exists on disk; snapshot overrides still construct App!
        let app = App::from_bundle(
            &core_path,
            core_text.into(),
            NodeOverrides::Snapshots(vec![ConfigFileSnapshot {
                path: companion_path,
                text: companion_text.into(),
            }]),
            RoutingOverride::Text(Some("default_action = 'proxy:live-node'\n".into())),
            None,
        )
        .unwrap();
        assert!(app.outbounds.contains_key("live-node"));
    }

    #[test]
    fn nodes_config_proxy_groups_merge_overrides_conflicts_and_subscription_synthesis() {
        let dir = tempfile::tempdir().unwrap();
        let core_path = dir.path().join("core.toml");
        let routing_path = astra_model::config::routing::routing_path_for(&core_path);
        let a_path = dir.path().join("core.a.nodes.toml");
        let b_path = dir.path().join("core.b.nodes.toml");
        let hk_path = dir.path().join("core.hk.nodes.toml");
        let empty_sub_path = dir.path().join("core.empty.nodes.toml");
        let dup_sub_path = dir.path().join("core.dup.nodes.toml");

        std::fs::write(&routing_path, "default_action = 'proxy:PROXY'\n").unwrap();
        std::fs::write(
            &a_path,
            "\
[[outbounds]]
tag = 'a1'
kind = 'socks5'
server = '127.0.0.1:2001'

[[outbounds]]
tag = 'a2'
kind = 'socks5'
server = '127.0.0.1:2002'

[proxy_groups.PROXY]
mode = 'select'
members = ['a1', 'a2']

[proxy_groups.GroupA]
mode = 'auto'
members = ['a1', 'a2']

[proxy_groups.Shared]
mode = 'select'
members = ['a1']
",
        )
        .unwrap();
        std::fs::write(
            &b_path,
            "\
[[outbounds]]
tag = 'b1'
kind = 'socks5'
server = '127.0.0.1:2003'

[proxy_groups.PROXY]
mode = 'select'
members = ['a2', 'b1']

[proxy_groups.GroupB]
mode = 'select'
members = ['b1']

[proxy_groups.Shared]
mode = 'select'
members = ['a1']
",
        )
        .unwrap();
        std::fs::write(
            &hk_path,
            "\
[subscription]
url = 'https://sub.example.com/hk'
proxy = 'DIRECT'

[[outbounds]]
tag = 'hk-1'
kind = 'socks5'
server = '127.0.0.1:2004'

[[outbounds]]
tag = 'hk-2'
kind = 'socks5'
server = '127.0.0.1:2005'
",
        )
        .unwrap();
        std::fs::write(
            &empty_sub_path,
            "[subscription]\nurl = 'https://sub.example.com/empty'\nproxy = 'DIRECT'\n",
        )
        .unwrap();
        std::fs::write(
            &dup_sub_path,
            "\
[subscription]
url = 'https://sub.example.com/dup'
proxy = 'DIRECT'

[[outbounds]]
tag = 'dup'
kind = 'socks5'
server = '127.0.0.1:2006'
",
        )
        .unwrap();

        // core.toml overrides GroupA (Select instead of Auto) and lists all node_files.
        std::fs::write(
            &core_path,
            "\
socks5_listen = '127.0.0.1:1080'
node_files = ['core.a.nodes.toml', 'core.b.nodes.toml', 'core.hk.nodes.toml', 'core.empty.nodes.toml', 'core.dup.nodes.toml']

[proxy_groups.GroupA]
mode = 'select'
members = ['a2']
",
        )
        .unwrap();

        let app = App::load(&core_path).unwrap();
        assert_eq!(app.config.proxy_groups["PROXY"].members, vec!["a1", "a2", "b1"]);
        assert_eq!(app.config.proxy_groups["GroupA"].mode, astra_model::groups::Mode::Select);
        assert_eq!(app.config.proxy_groups["GroupA"].members, vec!["a2"]);
        assert_eq!(app.config.proxy_groups["GroupB"].members, vec!["b1"]);
        assert_eq!(app.config.proxy_groups["Shared"].members, vec!["a1"]);
        // Auto-synthesized Select group for non-empty subscription file, avoided collision on 'dup', skipped empty!
        assert_eq!(app.config.proxy_groups["hk"].members, vec!["hk-1", "hk-2"]);
        assert!(!app.config.proxy_groups.contains_key("empty"));
        assert_eq!(app.config.proxy_groups["dup-subscription-1"].members, vec!["dup"]);
        assert!(app.has_subscriptions());

        // If a node file already groups its subscription nodes, do NOT synthesize an extra group.
        std::fs::write(
            &hk_path,
            "\
[subscription]
url = 'https://sub.example.com/hk'
proxy = 'DIRECT'

[proxy_groups.HK-Auto]
mode = 'auto'
members = ['hk-1', 'hk-2']

[[outbounds]]
tag = 'hk-1'
kind = 'socks5'
server = '127.0.0.1:2004'

[[outbounds]]
tag = 'hk-2'
kind = 'socks5'
server = '127.0.0.1:2005'
",
        )
        .unwrap();
        let app2 = App::load(&core_path).unwrap();
        assert!(!app2.config.proxy_groups.contains_key("hk"));
        assert_eq!(app2.config.proxy_groups["HK-Auto"].members, vec!["hk-1", "hk-2"]);

        // If PROXY explicitly references the subscription stem while another node file
        // includes its nodes in another group (e.g. AUTO), still synthesize the stem group!
        let hk_plain = dir.path().join("core.hk2.nodes.toml");
        let auto_comp = astra_model::config::nodes::nodes_path_for(&core_path);
        std::fs::write(
            &hk_plain,
            "\
[subscription]
url = 'https://sub.example.com/hk2'
proxy = 'DIRECT'

[[outbounds]]
tag = 'hk2-1'
kind = 'socks5'
server = '127.0.0.1:2007'
",
        )
        .unwrap();
        std::fs::write(
            &auto_comp,
            "\
[proxy_groups.AUTO]
mode = 'auto'
members = ['hk2-1']
",
        )
        .unwrap();
        std::fs::write(
            &core_path,
            "\
socks5_listen = '127.0.0.1:1080'
node_files = ['core.hk2.nodes.toml']

[proxy_groups.PROXY]
mode = 'select'
members = ['hk2', 'AUTO']
",
        )
        .unwrap();
        let app3 = App::load(&core_path).unwrap();
        assert_eq!(app3.config.proxy_groups["hk2"].members, vec!["hk2-1"]);
        assert_eq!(app3.config.proxy_groups["AUTO"].members, vec!["hk2-1"]);
        assert_eq!(app3.config.proxy_groups["PROXY"].members, vec!["hk2", "AUTO"]);

        // Conflicting non-PROXY groups across two .nodes.toml files must error.
        let b_plain_core = dir.path().join("core.conflict.toml");
        std::fs::write(
            &b_plain_core,
            "socks5_listen = '127.0.0.1:1080'\nnode_files = ['core.a.nodes.toml', 'core.b.nodes.toml']\n",
        )
        .unwrap();
        std::fs::write(
            &b_path,
            "\
[[outbounds]]
tag = 'b1'
kind = 'socks5'
server = '127.0.0.1:2003'

[proxy_groups.Shared]
mode = 'auto'
members = ['b1']
",
        )
        .unwrap();
        let err = App::load(&b_plain_core).err().unwrap();
        assert!(
            format!("{err:#}").contains("conflicting proxy group `Shared`"),
            "{err:#}"
        );
    }

    #[test]
    fn native_interfaces_compiles_only_reachable_outbounds_including_dialer_proxy() {
        let core_text = r#"
socks5_listen = '127.0.0.1:1080'

[[outbounds]]
kind = 'socks5'
tag = 'hop1'
server = '127.0.0.1:1001'

[[outbounds]]
kind = 'socks5'
tag = 'leaf'
server = '127.0.0.1:1002'
dialer_proxy = 'hop1'

[[outbounds]]
kind = 'socks5'
tag = 'unrelated'
server = '127.0.0.1:1003'

[proxy_groups.outer]
members = ['inner']
interface = 'en0'

[proxy_groups.inner]
members = ['leaf']

[proxy_groups.PROXY]
members = ['outer', 'unrelated']
"#;
        let app = App::from_texts(
            std::path::Path::new("iface-subset.toml"),
            core_text.into(),
            Some("default_action = 'proxy:PROXY'\n".into()),
        )
        .unwrap();
        let en0_registry = app.native_interfaces.get("en0").expect("en0 compiled");
        assert!(en0_registry.contains_key("leaf"));
        assert!(en0_registry.contains_key("hop1"));
        assert!(
            !en0_registry.contains_key("unrelated"),
            "unreachable outbound should not be compiled for interface en0"
        );
        // Default registry still contains all outbounds.
        assert!(app.native.contains_key("unrelated"));
    }
}
