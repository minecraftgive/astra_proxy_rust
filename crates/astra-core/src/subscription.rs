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
    collections::{BTreeMap, HashSet},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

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
    let mut app = match App::from_bundle(
        config,
        original.source_text.clone(),
        NodeOverrides::Snapshots(original.node_file_snapshots()),
        RoutingOverride::Text(routing),
        Some(&filtered),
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

/// Refresh a stopped instance without starting listeners or changing OS settings.
pub(crate) async fn refresh_once(config: &Path, original: App) -> Result<String> {
    let started = std::time::Instant::now();
    ensure!(
        !original.config.subscriptions.is_empty(),
        "No subscriptions configured"
    );
    let mut app = Arc::new(cached_app(config, original));
    tracing::info!(
        subscriptions = app.config.subscriptions.len(),
        mode = "stopped",
        "subscription refresh started"
    );
    let mut updated = 0;
    let mut unchanged = 0;
    let mut failed = Vec::new();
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
