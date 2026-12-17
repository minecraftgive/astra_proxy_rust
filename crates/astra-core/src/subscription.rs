//! Proxy Core owns the subscription's last validated runtime overlay.
use crate::{
    config::{OutboundConfig, ProxyConfig},
    App, NodeOverrides, RoutingOverride,
};
use anyhow::{ensure, Context, Result};
use astra_convert::subscription::Subscription;
use astra_model::config::subscription::{SubscriptionOverlay, SubscriptionOverlayCache};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NodeFileSubscription {
    pub(crate) path: PathBuf,
    pub(crate) name: String,
    pub(crate) settings: Subscription,
}

pub(crate) struct PreparedNodeFileUpdate {
    pub(crate) target_path: PathBuf,
    pub(crate) original_text: String,
    pub(crate) updated_text: String,
    pub(crate) app: App,
    pub(crate) managed_nodes: usize,
    pub(crate) managed_groups: usize,
}

pub(crate) fn node_source_stem(
    core_path: &Path,
    node_path: &Path,
    kind: astra_ipc::management::v2::NodeSourceKind,
) -> String {
    if kind == astra_ipc::management::v2::NodeSourceKind::Companion {
        return "subscription".to_owned();
    }
    let core_stem = core_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("core");
    let file_name = node_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("subscription");
    let stripped = file_name
        .strip_suffix(".nodes.toml")
        .or_else(|| file_name.strip_suffix(".toml"))
        .unwrap_or(file_name);
    let prefix = format!("{core_stem}.");
    let candidate = stripped
        .strip_prefix(&prefix)
        .filter(|rest| !rest.is_empty())
        .unwrap_or(stripped);
    if candidate.is_empty() {
        "subscription".to_owned()
    } else {
        candidate.to_owned()
    }
}

pub(crate) fn unique_group_name(
    stem: &str,
    manual_tags: &HashSet<String>,
    existing_groups: &BTreeMap<String, astra_model::groups::Group>,
) -> String {
    let truncated: String = stem
        .chars()
        .scan(0usize, |len, c| {
            *len += c.len_utf8();
            (*len <= 42).then_some(c)
        })
        .collect();
    let base = if truncated.trim().is_empty() {
        "subscription".to_owned()
    } else {
        truncated
    };
    let mut name = base.clone();
    let mut index = 1usize;
    while astra_model::groups::reserved(&name)
        || manual_tags.contains(&name)
        || existing_groups.contains_key(&name)
    {
        name = format!("{base}-subscription-{index}");
        index += 1;
    }
    name
}

fn truncate_tag_with_suffix(base: &str, suffix_num: usize) -> String {
    let suffix = format!("-{suffix_num}");
    let max_base_bytes = 64usize.saturating_sub(suffix.len());
    let prefix: String = base
        .chars()
        .scan(0usize, |len, c| {
            *len += c.len_utf8();
            (*len <= max_base_bytes).then_some(c)
        })
        .collect();
    format!("{prefix}{suffix}")
}

fn set_outbound_tag(outbound: &mut OutboundConfig, next: String) {
    match outbound {
        OutboundConfig::Native { tag, .. }
        | OutboundConfig::Socks5 { tag, .. }
        | OutboundConfig::Http { tag, .. } => *tag = next,
    }
}

fn set_outbound_dialer_proxy(outbound: &mut OutboundConfig, next: Option<String>) {
    match outbound {
        OutboundConfig::Native { dialer_proxy, .. }
        | OutboundConfig::Socks5 { dialer_proxy, .. }
        | OutboundConfig::Http { dialer_proxy, .. } => *dialer_proxy = next,
    }
}

fn deduplicate_outbounds_against(
    outbounds: &mut [OutboundConfig],
    groups: &mut BTreeMap<String, astra_model::groups::Group>,
    forbidden_tags: &HashSet<String>,
) {
    let mut used = forbidden_tags.clone();
    for reserved in ["PROXY", "DIRECT", "REJECT", "REJECT-DROP"] {
        used.insert(reserved.to_owned());
    }
    let mut renames: HashMap<String, String> = HashMap::new();
    for outbound in outbounds.iter_mut() {
        let orig = outbound.tag().to_owned();
        if used.contains(&orig) {
            let mut index = 2usize;
            let next = loop {
                let candidate = truncate_tag_with_suffix(&orig, index);
                if !used.contains(&candidate) {
                    break candidate;
                }
                index += 1;
            };
            used.insert(next.clone());
            set_outbound_tag(outbound, next.clone());
            renames.entry(orig).or_insert(next);
        } else {
            used.insert(orig);
        }
    }
    if renames.is_empty() {
        return;
    }
    for outbound in outbounds.iter_mut() {
        if let Some(dp) = outbound.dialer_proxy().map(str::to_owned) {
            if let Some(next_dp) = renames.get(&dp) {
                set_outbound_dialer_proxy(outbound, Some(next_dp.clone()));
            }
        }
    }
    for group in groups.values_mut() {
        for member in &mut group.members {
            if let Some(next_member) = renames.get(member.as_str()) {
                *member = next_member.clone();
            }
        }
        if let Some(selected) = &mut group.selected {
            if let Some(next_selected) = renames.get(selected.as_str()) {
                *selected = next_selected.clone();
            }
        }
    }
}

pub(crate) fn write_node_file_atomically(target_path: &Path, updated_text: &str) -> Result<()> {
    let meta = std::fs::symlink_metadata(target_path)
        .with_context(|| format!("inspect node file {}", target_path.display()))?;
    ensure!(
        !meta.file_type().is_symlink() && meta.file_type().is_file(),
        "node file {} must be a regular non-symlink file",
        target_path.display()
    );
    ensure!(
        !meta.permissions().readonly(),
        "node file {} is read-only",
        target_path.display()
    );
    astra_platform::storage::atomic_write(
        target_path,
        updated_text.as_bytes(),
        astra_platform::storage::WritePolicy {
            create_parent: false,
            private: true,
            adopt_owner: true,
            sync_directory: true,
            reject_symlinks: true,
        },
    )
    .with_context(|| format!("write node file {}", target_path.display()))?;
    Ok(())
}

/// HTTP(S) downloads follow the configured group or outbound, including redirects.
pub(crate) async fn download(
    app: &App,
    url: &str,
    user_agent: &str,
    proxy: &str,
) -> Result<String> {
    use astra_convert::subscription::{diagnostics, http as subscription_http};
    use http_body_util::{BodyExt, Empty};
    use hyper_util::rt::TokioIo;
    use tokio_rustls::{
        rustls::{self, pki_types::ServerName, RootCertStore},
        TlsConnector,
    };
    struct Driver(tokio::task::JoinHandle<()>);
    impl Drop for Driver {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let phase = std::sync::atomic::AtomicUsize::new(0);
    let received = std::sync::atomic::AtomicUsize::new(0);
    let started = std::time::Instant::now();
    tokio::time::timeout(subscription_http::TIMEOUT, async {
        let mut url = url::Url::parse(url)?;
        for redirect in 0..=subscription_http::MAX_REDIRECTS {
            astra_convert::subscription::validate_url(url.as_str())?;
            let endpoint = diagnostics::endpoint(url.as_str());
            tracing::info!(%endpoint, proxy, user_agent, redirect,
                timeout_secs = subscription_http::TIMEOUT.as_secs(),
                "subscription HTTP request started");
            let host = url
                .host_str()
                .context("subscription host missing")?
                .trim_matches(['[', ']']);
            let target = astra_model::Target {
                host: host.into(),
                port: url
                    .port_or_known_default()
                    .context("subscription port missing")?,
            };
            phase.store(0, Ordering::Relaxed);
            received.store(0, Ordering::Relaxed);
            let mut connection = app
                .connect(&target, &astra_model::RouteAction::Proxy(proxy.into()))
                .await
                .with_context(|| {
                    format!(
                        "connect to subscription server {host}:{} (DNS/TCP/egress)",
                        target.port
                    )
                })?;
            tracing::info!(%endpoint, proxy, elapsed_ms = started.elapsed().as_millis() as u64,
                "subscription server connected (DNS/TCP/egress)");
            if url.scheme() == "https" {
                phase.store(1, Ordering::Relaxed);
                let mut roots = RootCertStore::empty();
                roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                let config = rustls::ClientConfig::builder_with_provider(Arc::new(
                    rustls::crypto::aws_lc_rs::default_provider(),
                ))
                .with_safe_default_protocol_versions()?
                .with_root_certificates(roots)
                .with_no_client_auth();
                connection = Box::new(
                    TlsConnector::from(Arc::new(config))
                        .connect(ServerName::try_from(host.to_owned())?, connection)
                        .await
                        .context("subscription TLS handshake/certificate validation")?,
                );
                tracing::info!(%endpoint, elapsed_ms = started.elapsed().as_millis() as u64,
                    "subscription TLS handshake completed");
            }
            phase.store(2, Ordering::Relaxed);
            let uri: http::Uri = url.as_str().parse()?;
            let (mut sender, driver) = hyper::client::conn::http1::Builder::new()
                .max_buf_size(16 * 1024)
                .handshake(TokioIo::new(connection))
                .await
                .context("subscription HTTP handshake")?;
            let _driver = Driver(tokio::spawn(async move {
                let _ = driver.await;
            }));
            let response = sender
                .send_request(
                    hyper::Request::builder()
                        .uri(uri.path_and_query().map_or("/", |part| part.as_str()))
                        .header(
                            "Host",
                            uri.authority()
                                .context("subscription authority missing")?
                                .as_str(),
                        )
                        .header("User-Agent", user_agent)
                        .header("Accept", "*/*")
                        .header("Accept-Encoding", subscription_http::ACCEPT_ENCODING)
                        .header("Connection", "close")
                        .body(Empty::<bytes::Bytes>::new())?,
                )
                .await
                .context("send subscription HTTP request/read response headers")?;
            let encoding = response.headers().get("Content-Encoding")
                .map(|value| value.to_str()).transpose().context("invalid Content-Encoding header")?
                .unwrap_or("identity").to_owned();
            let content_type = response.headers().get("Content-Type")
                .and_then(|value| value.to_str().ok()).unwrap_or("unknown");
            tracing::info!(%endpoint, status = response.status().as_u16(),
                content_type = %diagnostics::error(&anyhow::anyhow!(content_type.to_owned())),
                content_encoding = %diagnostics::error(&anyhow::anyhow!(encoding.clone())),
                content_length = ?response.headers().get("Content-Length").and_then(|value| value.to_str().ok()).and_then(|value| value.parse::<u64>().ok()),
                elapsed_ms = started.elapsed().as_millis() as u64, "subscription HTTP response received");
            if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                ensure!(redirect < subscription_http::MAX_REDIRECTS, "too many subscription redirects (limit 10)");
                let next = url.join(
                    response
                        .headers()
                        .get("location")
                        .context("redirect location missing")?
                        .to_str()?,
                )?;
                astra_convert::subscription::validate_redirect(url.as_str(), next.as_str())?;
                tracing::info!(%endpoint, next_endpoint = %diagnostics::endpoint(next.as_str()), redirect = redirect + 1,
                    "subscription HTTP redirect");
                url = next;
                continue;
            }
            ensure!(
                response.status().is_success(),
                "subscription HTTP {}",
                response.status()
            );
            phase.store(3, Ordering::Relaxed);
            let mut body = response.into_body();
            let mut data = Vec::new();
            while let Some(frame) = body.frame().await {
                if let Ok(chunk) = frame
                    .with_context(|| format!("read subscription response body (received {} bytes)", data.len()))?
                    .into_data()
                {
                    ensure!(
                        data.len() + chunk.len() <= 8 * 1024 * 1024,
                        "subscription exceeds 8 MiB"
                    );
                    data.extend_from_slice(&chunk);
                    received.store(data.len(), Ordering::Relaxed);
                }
            }
            let wire_bytes = data.len();
            let text = subscription_http::decode(data.as_slice(), &encoding)?;
            tracing::info!(%endpoint, wire_bytes, bytes = text.len(), redirects = redirect,
                elapsed_ms = started.elapsed().as_millis() as u64, "subscription download completed");
            return Ok(text);
        }
        unreachable!()
    })
    .await
    .with_context(|| {
        format!(
            "subscription download timed out after 30s during {} (received {} bytes)",
            [
                "DNS/TCP/egress connect",
                "TLS handshake",
                "HTTP response headers",
                "response body"
            ][phase.load(Ordering::Relaxed)],
            received.load(Ordering::Relaxed)
        )
    })?
}

pub(crate) struct OverlayState {
    pub(crate) cache: SubscriptionOverlayCache,
    pub(crate) saved: AtomicBool,
}

impl OverlayState {
    fn new(cache: SubscriptionOverlayCache, saved: bool) -> Self {
        Self {
            cache,
            saved: AtomicBool::new(saved),
        }
    }
}

#[derive(Deserialize, Default)]
struct ConvertedOverlayPayload {
    #[serde(default)]
    outbounds: Vec<OutboundConfig>,
    #[serde(default)]
    proxy_groups: BTreeMap<String, astra_model::groups::Group>,
}

fn path(config: &Path) -> Result<PathBuf> {
    Ok(astra_platform::storage::runtime_path(
        config,
        "subscriptions",
    )?)
}

fn read(config: &Path) -> Option<OverlayState> {
    let load = || -> Result<OverlayState> {
        let mut bytes = Vec::new();
        let runtime = path(config)?;
        std::fs::File::open(if runtime.exists() {
            runtime
        } else {
            config.with_extension("subscription-cache.json")
        })?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= 16 * 1024 * 1024,
            "subscription cache too large"
        );
        let cache: SubscriptionOverlayCache = serde_json::from_slice(&bytes)?;
        ensure!(
            cache.version == SubscriptionOverlayCache::VERSION,
            "unsupported subscription cache version"
        );
        Ok(OverlayState::new(cache, true))
    };
    load().ok()
}

/// Apply subscription groups and optional cached/updated overlay AFTER manual node sources are merged.
/// Rejects any overlay whose node or group tag collides with any manual node tag.
pub(crate) fn apply_overlay(
    config: &mut ProxyConfig,
    manual_tags: &HashSet<String>,
    merged_sourced: &mut Vec<(OutboundConfig, String)>,
    overlay: Option<&SubscriptionOverlayCache>,
) -> Result<()> {
    if config.subscriptions.is_empty() {
        return Ok(());
    }
    let sources: Vec<(String, Subscription)> = config
        .subscriptions
        .iter()
        .map(|(name, settings)| (name.clone(), settings.clone()))
        .collect();
    for (source_name, sub_settings) in sources {
        let existing = config
            .proxy_groups
            .iter()
            .find(|(_, g)| g.subscription.as_deref() == Some(source_name.as_str()))
            .map(|(name, _)| name.clone());
        let group_name = if let Some(name) = existing {
            name
        } else {
            let stem: String = source_name
                .chars()
                .scan(0usize, |len, c| {
                    *len += c.len_utf8();
                    (*len <= 42).then_some(c)
                })
                .collect();
            let mut name = stem.clone();
            let mut index = 1usize;
            while name == "PROXY"
                || astra_model::groups::builtin(&name)
                || manual_tags.contains(&name)
                || config.proxy_groups.contains_key(&name)
            {
                name = format!("{stem}-subscription-{index}");
                index += 1;
            }
            config.proxy_groups.insert(
                name.clone(),
                astra_model::groups::Group {
                    subscription: Some(source_name.clone()),
                    mode: astra_model::groups::Mode::Select,
                    include_in_proxy: true,
                    ..Default::default()
                },
            );
            name
        };

        let matched = overlay
            .and_then(|cache| cache.subscriptions.get(&source_name))
            .filter(|entry| entry.url == sub_settings.url);
        if let Some(entry) = matched {
            for outbound in &entry.outbounds {
                let tag = outbound.tag();
                ensure!(
                    !manual_tags.contains(tag),
                    "subscription `{source_name}` node `{tag}` conflicts with a manual node"
                );
            }
            let label = format!("subscription:{source_name}");
            let mut available = HashSet::with_capacity(entry.outbounds.len());
            for outbound in &entry.outbounds {
                available.insert(outbound.tag());
                merged_sourced.push((outbound.clone(), label.clone()));
            }
            if let Some(sub) = config.subscriptions.get_mut(&source_name) {
                sub.managed_nodes = entry.managed_nodes.clone();
                sub.managed_groups = entry.managed_groups.clone();
            }
            let members: Vec<String> = entry
                .managed_nodes
                .iter()
                .filter(|tag| available.contains(tag.as_str()))
                .cloned()
                .collect();
            if let Some(group) = config.proxy_groups.get_mut(&group_name) {
                group.members = members;
                if group
                    .selected
                    .as_ref()
                    .is_some_and(|selected| !group.members.contains(selected))
                {
                    group.selected = None;
                }
            }
            if sub_settings.import_groups {
                for (gname, imported_group) in &entry.groups {
                    ensure!(
                        !manual_tags.contains(gname),
                        "subscription `{source_name}` group `{gname}` conflicts with a manual node"
                    );
                    if astra_model::groups::builtin(gname)
                        || config.proxy_groups.contains_key(gname)
                    {
                        continue;
                    }
                    config
                        .proxy_groups
                        .insert(gname.clone(), imported_group.clone());
                }
            }
        } else if let Some(group) = config.proxy_groups.get_mut(&group_name) {
            group.members.retain(|tag| manual_tags.contains(tag));
        }
    }
    Ok(())
}

pub(crate) fn cached_app(config: &Path, original: App) -> App {
    if original.config.subscriptions.is_empty() {
        return original;
    }
    restore_app(config, original, read(config).map(Arc::new))
}

fn filtered_cache_for(original: &App, previous: &SubscriptionOverlayCache) -> SubscriptionOverlayCache {
    let subscriptions = previous
        .subscriptions
        .iter()
        .filter(|(name, entry)| {
            original
                .config
                .subscriptions
                .get(*name)
                .is_some_and(|settings| settings.url == entry.url)
        })
        .map(|(name, entry)| (name.clone(), entry.clone()))
        .collect();
    SubscriptionOverlayCache::new(subscriptions)
}

pub(crate) fn restore_app(
    config: &Path,
    original: App,
    previous: Option<Arc<OverlayState>>,
) -> App {
    if original.config.subscriptions.is_empty() {
        return original;
    }
    let Some(previous) = previous else {
        return original;
    };
    let filtered = filtered_cache_for(&original, &previous.cache);
    if filtered.subscriptions.is_empty() {
        return original;
    }
    let routing = (!original.routing_text.is_empty()).then(|| original.routing_text.clone());
    let mut app = match App::from_bundle_with_rules(
        config,
        original.source_text.clone(),
        NodeOverrides::Snapshots(original.node_file_snapshots()),
        RoutingOverride::Text(routing),
        Some(&filtered),
        Some(original.rules.clone()),
    ) {
        Ok(app) => app,
        Err(error) => {
            tracing::warn!(
                error = %astra_convert::subscription::diagnostics::error(&error),
                "subscription cache validation failed"
            );
            return original;
        }
    };
    app.subscription_cache = Some(if filtered == previous.cache {
        previous
    } else {
        Arc::new(OverlayState::new(filtered, false))
    });
    tracing::info!("validated subscription cache loaded");
    app
}

pub(crate) async fn prepare_update(
    config: &Path,
    current: Arc<App>,
    source: &str,
    settings: Subscription,
) -> Result<Option<App>> {
    let config = config.to_owned();
    let source = source.to_owned();
    let runtime = tokio::runtime::Handle::current();
    let span = tracing::info_span!("subscription_update", subscription = %source);
    tokio::task::spawn_blocking(move || {
        let _entered = span.enter();
        let converted = astra_convert::subscription::fetch_with(
            &settings,
            config.parent().context("config has no parent")?,
            &|url, agent| runtime.block_on(download(&current, url, agent, &settings.proxy)),
        )
        .context("fetch subscription nodes")?;
        tracing::info!(subscription = %source, nodes = converted.nodes,
            warnings = converted.warnings.len(), "subscription converted");
        for warning in converted.warnings.iter().take(50) {
            tracing::warn!(subscription = %source,
                detail = %astra_convert::subscription::diagnostics::error(&anyhow::anyhow!(warning.clone())),
                "subscription conversion warning");
        }
        if converted.warnings.len() > 50 {
            tracing::warn!(subscription = %source, omitted = converted.warnings.len() - 50,
                "additional subscription conversion warnings omitted");
        }
        let payload: ConvertedOverlayPayload =
            toml::from_str(&converted.core).context("parse converted subscription overlay")?;
        ensure!(
            !payload.outbounds.is_empty(),
            "subscription contains no supported nodes"
        );
        astra_model::config::nodes::NodesConfig {
            outbounds: payload.outbounds.clone(),
            ..Default::default()
        }
        .validate_local()
        .context("validate subscription nodes")?;

        let managed_nodes: Vec<String> = payload
            .outbounds
            .iter()
            .map(|o| o.tag().to_owned())
            .collect();
        let mut groups = BTreeMap::new();
        let mut managed_groups = Vec::new();
        if settings.import_groups {
            for (gname, mut group) in payload.proxy_groups {
                if current
                    .config
                    .proxy_groups
                    .get(&gname)
                    .is_some_and(|existing| existing.subscription.is_none())
                {
                    continue;
                }
                if astra_model::groups::builtin(&gname) {
                    continue;
                }
                if let Some(prev_group) = current
                    .subscription_cache
                    .as_ref()
                    .and_then(|s| s.cache.subscriptions.get(&source))
                    .and_then(|ov| ov.groups.get(&gname))
                {
                    group.disconnect_on_manual = prev_group.disconnect_on_manual;
                    group.disconnect_on_auto = prev_group.disconnect_on_auto;
                    group.disconnect_on_failure = prev_group.disconnect_on_failure;
                    group.disconnect_on_recovery = prev_group.disconnect_on_recovery;
                    group.disconnect_on_config_change = prev_group.disconnect_on_config_change;
                    if group.selected.is_none() {
                        if let Some(sel) = &prev_group.selected {
                            if group.mode != astra_model::groups::Mode::Relay
                                && (group.members.contains(sel)
                                    || (group.include_all && managed_nodes.contains(sel)))
                            {
                                group.selected = Some(sel.clone());
                            }
                        }
                    }
                }
                managed_groups.push(gname.clone());
                groups.insert(gname, group);
            }
        }
        let new_overlay = SubscriptionOverlay {
            url: settings.url.clone(),
            outbounds: payload.outbounds,
            groups,
            managed_nodes,
            managed_groups,
        };
        if current
            .subscription_cache
            .as_ref()
            .and_then(|s| s.cache.subscriptions.get(&source))
            == Some(&new_overlay)
        {
            return Ok(None);
        }

        let mut next_subscriptions = current
            .subscription_cache
            .as_ref()
            .map(|s| filtered_cache_for(&current, &s.cache).subscriptions)
            .unwrap_or_default();
        next_subscriptions.insert(source.clone(), new_overlay);
        let next_cache = SubscriptionOverlayCache::new(next_subscriptions);

        let routing = (!current.routing_text.is_empty()).then(|| current.routing_text.clone());
        let mut app = App::from_bundle(
            &config,
            current.source_text.clone(),
            NodeOverrides::Snapshots(current.node_file_snapshots()),
            RoutingOverride::Text(routing),
            Some(&next_cache),
        )
        .context("validate subscription overlay with local configuration")?;
        app.subscription_cache = Some(Arc::new(OverlayState::new(next_cache, false)));
        Ok(Some(app))
    })
    .await
    .context("subscription refresh worker failed")?
}

pub(crate) async fn prepare_node_file_update(
    config: &Path,
    current: Arc<App>,
    target_path: PathBuf,
    label: String,
    settings: Subscription,
) -> Result<Option<PreparedNodeFileUpdate>> {
    let config = config.to_owned();
    let runtime = tokio::runtime::Handle::current();
    let span = tracing::info_span!("node_file_subscription_update", subscription = %label);
    tokio::task::spawn_blocking(move || {
        let _entered = span.enter();
        let target_norm = crate::normalize_path_for_match(&target_path);
        let target_source = current
            .node_sources
            .iter()
            .find(|source| {
                source.path == target_path
                    || crate::normalize_path_for_match(&source.path) == target_norm
            })
            .with_context(|| format!("missing node source {}", target_path.display()))?;
        let original_text = target_source.text.clone();
        let existing_nodes = astra_model::config::nodes::validate_nodes_text(&original_text)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("validate node file {}", target_source.path.display()))?;

        let meta = std::fs::symlink_metadata(&target_source.path)
            .with_context(|| format!("inspect node file {}", target_source.path.display()))?;
        ensure!(
            !meta.file_type().is_symlink() && meta.file_type().is_file(),
            "node file {} must be a regular non-symlink file",
            target_source.path.display()
        );
        ensure!(
            !meta.permissions().readonly(),
            "node file {} is read-only",
            target_source.path.display()
        );

        let converted = astra_convert::subscription::fetch_with(
            &settings,
            config.parent().context("config has no parent")?,
            &|url, agent| runtime.block_on(download(&current, url, agent, &settings.proxy)),
        )
        .context("fetch subscription nodes")?;
        tracing::info!(
            subscription = %label,
            nodes = converted.nodes,
            warnings = converted.warnings.len(),
            "subscription converted"
        );
        for warning in converted.warnings.iter().take(50) {
            tracing::warn!(
                subscription = %label,
                detail = %astra_convert::subscription::diagnostics::error(&anyhow::anyhow!(warning.clone())),
                "subscription conversion warning"
            );
        }
        if converted.warnings.len() > 50 {
            tracing::warn!(
                subscription = %label,
                omitted = converted.warnings.len() - 50,
                "additional subscription conversion warnings omitted"
            );
        }
        let mut payload: ConvertedOverlayPayload =
            toml::from_str(&converted.core).context("parse converted subscription overlay")?;
        ensure!(
            !payload.outbounds.is_empty(),
            "subscription contains no supported nodes"
        );
        astra_model::config::nodes::NodesConfig {
            outbounds: payload.outbounds.clone(),
            ..Default::default()
        }
        .validate_local()
        .context("validate subscription nodes")?;

        let prev_managed_nodes: HashSet<&str> =
            settings.managed_nodes.iter().map(String::as_str).collect();
        let prev_managed_groups: HashSet<&str> =
            settings.managed_groups.iter().map(String::as_str).collect();
        let local_outbounds: Vec<OutboundConfig> = existing_nodes
            .outbounds
            .iter()
            .filter(|ob| !prev_managed_nodes.contains(ob.tag()))
            .cloned()
            .collect();

        let mut forbidden_tags = HashSet::new();
        for source in &current.node_sources {
            if source.path == target_source.path {
                continue;
            }
            if let Ok(parsed) = astra_model::config::nodes::validate_nodes_text(&source.text) {
                for ob in parsed.outbounds {
                    forbidden_tags.insert(ob.tag().to_owned());
                }
                for gname in parsed.proxy_groups.keys() {
                    if gname != "PROXY" {
                        forbidden_tags.insert(gname.clone());
                    }
                }
            }
        }
        if let Ok((effective, _)) = astra_platform::config_migration::core_for_host(&current.source_text) {
            if let Ok(core_cfg) = toml::from_str::<ProxyConfig>(&effective) {
                for ob in core_cfg.outbounds {
                    forbidden_tags.insert(ob.tag().to_owned());
                }
                for gname in core_cfg.proxy_groups.keys() {
                    if gname != "PROXY" {
                        forbidden_tags.insert(gname.clone());
                    }
                }
            }
        }
        for ob in &local_outbounds {
            forbidden_tags.insert(ob.tag().to_owned());
        }
        for gname in existing_nodes.proxy_groups.keys() {
            if gname != "PROXY" && !prev_managed_groups.contains(gname.as_str()) {
                forbidden_tags.insert(gname.clone());
            }
        }

        deduplicate_outbounds_against(
            &mut payload.outbounds,
            &mut payload.proxy_groups,
            &forbidden_tags,
        );

        let managed_nodes: Vec<String> = payload
            .outbounds
            .iter()
            .map(|o| o.tag().to_owned())
            .collect();
        let managed_node_set: HashSet<&str> = managed_nodes.iter().map(String::as_str).collect();

        let mut next_groups: BTreeMap<String, astra_model::groups::Group> = BTreeMap::new();
        for (gname, mut group) in existing_nodes.proxy_groups.clone() {
            if prev_managed_groups.contains(gname.as_str()) {
                continue;
            }
            if !group.include_all
                && !group.members.is_empty()
                && group
                    .members
                    .iter()
                    .all(|m| prev_managed_nodes.contains(m.as_str()))
            {
                group.members = managed_nodes.clone();
                if group
                    .selected
                    .as_ref()
                    .is_some_and(|sel| !managed_node_set.contains(sel.as_str()))
                {
                    group.selected = None;
                }
            }
            next_groups.insert(gname, group);
        }

        let mut managed_groups = Vec::new();
        if settings.import_groups {
            for (gname, mut group) in payload.proxy_groups {
                if astra_model::groups::builtin(&gname) || next_groups.contains_key(&gname) {
                    continue;
                }
                if let Some(prev_group) = existing_nodes.proxy_groups.get(&gname) {
                    group.disconnect_on_manual = prev_group.disconnect_on_manual;
                    group.disconnect_on_auto = prev_group.disconnect_on_auto;
                    group.disconnect_on_failure = prev_group.disconnect_on_failure;
                    group.disconnect_on_recovery = prev_group.disconnect_on_recovery;
                    group.disconnect_on_config_change = prev_group.disconnect_on_config_change;
                    if group.selected.is_none() {
                        if let Some(sel) = &prev_group.selected {
                            if group.mode != astra_model::groups::Mode::Relay
                                && (group.members.contains(sel)
                                    || (group.include_all && managed_nodes.contains(sel)))
                            {
                                group.selected = Some(sel.clone());
                            }
                        }
                    }
                }
                managed_groups.push(gname.clone());
                next_groups.insert(gname, group);
            }
        }

        let mut next_outbounds = local_outbounds;
        next_outbounds.extend(payload.outbounds);

        let mut next_sub = settings.clone();
        next_sub.managed_nodes = managed_nodes;
        next_sub.managed_groups = managed_groups;

        let next_nodes = astra_model::config::nodes::NodesConfig {
            subscription: Some(next_sub.clone()),
            proxy_groups: next_groups,
            outbounds: next_outbounds,
        };
        if next_nodes == existing_nodes {
            return Ok(None);
        }
        next_nodes
            .validate_local()
            .context("validate updated node file")?;
        let updated_text =
            toml::to_string_pretty(&next_nodes).context("serialize updated node file")?;
        ensure!(
            updated_text.len() <= astra_model::config::NODES_DOCUMENT_LIMIT,
            "updated node file exceeds {} MiB",
            astra_model::config::NODES_DOCUMENT_LIMIT / (1024 * 1024)
        );
        astra_model::config::nodes::validate_nodes_text(&updated_text)
            .map_err(anyhow::Error::msg)
            .context("validate serialized updated node file")?;

        let mut updated_snapshots = current.node_file_snapshots();
        for snapshot in &mut updated_snapshots {
            if snapshot.path == target_source.path {
                snapshot.text = updated_text.clone();
            }
        }
        let routing = (!current.routing_text.is_empty()).then(|| current.routing_text.clone());
        let mut app = App::from_bundle(
            &config,
            current.source_text.clone(),
            NodeOverrides::Snapshots(updated_snapshots),
            RoutingOverride::Text(routing),
            current.subscription_cache.as_ref().map(|s| &s.cache),
        )
        .context("validate updated node file with local configuration")?;
        app.subscription_cache = current.subscription_cache.clone();

        Ok(Some(PreparedNodeFileUpdate {
            target_path: target_source.path.clone(),
            original_text,
            updated_text,
            app,
            managed_nodes: next_sub.managed_nodes.len(),
            managed_groups: next_sub.managed_groups.len(),
        }))
    })
    .await
    .context("subscription refresh worker failed")?
}

/// Refresh a stopped instance without starting listeners or changing OS settings.
pub(crate) async fn refresh_once(config: &Path, original: App) -> Result<String> {
    let started = std::time::Instant::now();
    ensure!(original.has_subscriptions(), "No subscriptions configured");
    let mut app = Arc::new(cached_app(config, original));
    let node_subs = app.node_subscriptions.clone();
    tracing::info!(
        subscriptions = app.config.subscriptions.len() + node_subs.len(),
        mode = "stopped",
        "subscription refresh started"
    );
    let mut updated = 0;
    let mut unchanged = 0;
    let mut failed = Vec::new();
    for node_sub in node_subs {
        let source_started = std::time::Instant::now();
        let endpoint = astra_convert::subscription::diagnostics::endpoint(&node_sub.settings.url);
        let previous_nodes = node_sub.settings.managed_nodes.len();
        tracing::info!(
            subscription = %node_sub.name,
            %endpoint,
            proxy = %node_sub.settings.proxy,
            import_groups = node_sub.settings.import_groups,
            previous_nodes,
            "subscription update started"
        );
        match prepare_node_file_update(
            config,
            app.clone(),
            node_sub.path.clone(),
            node_sub.name.clone(),
            node_sub.settings.clone(),
        )
        .await
        {
            Ok(Some(prepared)) => {
                let target_path = prepared.target_path.clone();
                let updated_text = prepared.updated_text.clone();
                let write_res = tokio::task::spawn_blocking(move || {
                    write_node_file_atomically(&target_path, &updated_text)
                })
                .await
                .context("node file write worker failed")
                .and_then(|res| res);
                match write_res {
                    Ok(()) => {
                        tracing::info!(
                            subscription = %node_sub.name,
                            %endpoint,
                            previous_nodes,
                            nodes = prepared.managed_nodes,
                            groups = prepared.managed_groups,
                            elapsed_ms = source_started.elapsed().as_millis() as u64,
                            "subscription validated and node file saved"
                        );
                        app = Arc::new(prepared.app);
                        updated += 1;
                    }
                    Err(error) => {
                        let detail = astra_convert::subscription::diagnostics::error(&error);
                        tracing::warn!(
                            subscription = %node_sub.name,
                            %endpoint,
                            previous_nodes,
                            elapsed_ms = source_started.elapsed().as_millis() as u64,
                            error = %detail,
                            "subscription node file write failed; previous nodes retained"
                        );
                        failed.push(format!("{}: {detail}", node_sub.name));
                    }
                }
            }
            Ok(None) => {
                tracing::info!(
                    subscription = %node_sub.name,
                    %endpoint,
                    "subscription unchanged"
                );
                unchanged += 1;
            }
            Err(error) => {
                let detail = astra_convert::subscription::diagnostics::error(&error);
                tracing::warn!(
                    subscription = %node_sub.name,
                    %endpoint,
                    previous_nodes,
                    elapsed_ms = source_started.elapsed().as_millis() as u64,
                    error = %detail,
                    "subscription download or validation failed; previous nodes retained"
                );
                failed.push(format!("{}: {detail}", node_sub.name));
            }
        }
    }
    for source in app.config.subscriptions.keys().cloned().collect::<Vec<_>>() {
        let settings = app.config.subscriptions[&source].clone();
        let source_started = std::time::Instant::now();
        let endpoint = astra_convert::subscription::diagnostics::endpoint(&settings.url);
        let previous_nodes = settings.managed_nodes.len();
        tracing::info!(subscription = %source, %endpoint,
            proxy = %settings.proxy, import_groups = settings.import_groups,
            previous_nodes, "subscription update started");
        match prepare_update(config, app.clone(), &source, settings).await {
            Ok(Some(candidate)) => {
                let managed = &candidate.config.subscriptions[&source];
                tracing::info!(subscription = %source, %endpoint, previous_nodes,
                    nodes = managed.managed_nodes.len(), groups = managed.managed_groups.len(),
                    elapsed_ms = source_started.elapsed().as_millis() as u64,
                    "subscription validated; awaiting cache save");
                app = Arc::new(candidate);
                updated += 1;
            }
            Ok(None) => {
                tracing::info!(subscription = %source, %endpoint, "subscription unchanged");
                unchanged += 1;
            }
            Err(error) => {
                let detail = astra_convert::subscription::diagnostics::error(&error);
                tracing::warn!(subscription = %source, %endpoint, previous_nodes,
                    elapsed_ms = source_started.elapsed().as_millis() as u64,
                    error = %detail,
                    "subscription download or validation failed; previous nodes retained");
                failed.push(format!("{source}: {detail}"));
            }
        }
    }
    let saved = save_pending(config, &app).await.inspect_err(|error| {
        tracing::warn!(updated, error = %astra_convert::subscription::diagnostics::error(error),
            "subscription cache save failed; previous cached nodes retained");
    });
    ensure!(
        updated + unchanged > 0,
        "Subscription update failed; previous nodes retained: {}",
        failed.join("; ")
    );
    let saved = saved?;
    tracing::info!(
        updated,
        unchanged,
        failed = failed.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "{}",
        if saved {
            "subscription refresh finished; node cache saved"
        } else {
            "subscription refresh finished"
        }
    );
    let mut message = format!("Updated {updated} subscriptions");
    if unchanged > 0 {
        message.push_str(&format!("; unchanged: {unchanged}"));
    }
    if !failed.is_empty() {
        message.push_str(&format!(
            "; failed (previous nodes retained): {}",
            failed.join(", ")
        ));
    }
    Ok(message)
}

pub(crate) async fn save_pending(config: &Path, app: &App) -> Result<bool> {
    let Some(state) = app.subscription_cache.as_ref() else {
        return Ok(false);
    };
    if state.saved.load(Ordering::Relaxed) {
        return Ok(false);
    }
    let config = config.to_owned();
    let state = state.clone();
    tokio::task::spawn_blocking(move || save(&config, &state))
        .await
        .context("subscription cache worker failed")??;
    Ok(true)
}

fn save(config: &Path, state: &OverlayState) -> Result<()> {
    let data = serde_json::to_vec(&state.cache)?;
    ensure!(
        data.len() <= 16 * 1024 * 1024,
        "subscription cache too large"
    );
    let target = path(config)?;
    astra_platform::storage::atomic_write(
        &target,
        &data,
        astra_platform::storage::WritePolicy::runtime(),
    )?;
    state.saved.store(true, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
#[path = "test/subscription_test.rs"]
mod tests;
