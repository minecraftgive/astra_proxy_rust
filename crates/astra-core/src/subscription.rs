//! Proxy Core owns the subscription's last validated runtime snapshot.
use crate::App;
use anyhow::{ensure, Result};
use astra_convert::subscription::{Subscription, LEGACY_SOURCE};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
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
    use anyhow::Context;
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

#[derive(Serialize, Deserialize)]
pub(crate) struct Cache {
    pub base: String,
    pub effective: String,
    #[serde(default)]
    pub subscriptions: BTreeMap<String, Subscription>,
    #[serde(rename = "ownership", skip_serializing)]
    legacy_ownership: Option<Subscription>,
    #[serde(skip)]
    saved: AtomicBool,
}

impl Cache {
    fn new(base: String, effective: String, app: &App) -> Self {
        Self {
            base,
            effective,
            subscriptions: app.config.subscription_sources(),
            legacy_ownership: None,
            saved: false.into(),
        }
    }

    fn attach(self, app: &mut App) {
        // Management snapshots expose the saved local configuration.
        app.source_text.clone_from(&self.base);
        app.subscription_cache = Some(Arc::new(self));
    }
}

fn path(config: &Path) -> Result<PathBuf> {
    Ok(astra_platform::storage::runtime_path(
        config,
        "subscriptions",
    )?)
}

fn read(config: &Path) -> Option<Cache> {
    let load = || -> Result<Cache> {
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
        let mut cache: Cache = serde_json::from_slice(&bytes)?;
        if let Some(old) = cache.legacy_ownership.take().filter(|s| !s.url.is_empty()) {
            cache
                .subscriptions
                .entry(LEGACY_SOURCE.into())
                .or_insert(old);
        }
        cache.saved.store(true, Ordering::Relaxed);
        Ok(cache)
    };
    load().ok()
}

fn effective_text(cache: &Cache) -> Result<String> {
    // Older caches kept ownership separately from the effective document.
    let effective = astra_platform::config_migration::core(&cache.effective)?;
    let mut doc: toml::Table = toml::from_str(&effective)?;
    let mut changed = false;
    for (name, source) in &cache.subscriptions {
        let settings = doc
            .get_mut("subscriptions")
            .and_then(|v| v.as_table_mut())
            .and_then(|s| s.get_mut(name))
            .and_then(|s| s.as_table_mut())
            .filter(|s| s.get("url").and_then(|v| v.as_str()) == Some(source.url.as_str()));
        if let Some(settings) = settings {
            for (key, tags) in [
                ("managed_nodes", &source.managed_nodes),
                ("managed_groups", &source.managed_groups),
            ] {
                let value = toml::Value::try_from(tags)?;
                if settings.get(key) != Some(&value) {
                    settings.insert(key.into(), value);
                    changed = true;
                }
            }
        }
    }
    if changed {
        Ok(toml::to_string_pretty(&doc)?)
    } else {
        Ok(effective.into_owned())
    }
}

pub(crate) fn cached_app(config: &Path, original: App) -> App {
    restore_app(config, original, read(config).map(Arc::new))
}

pub(crate) fn restore_app(config: &Path, original: App, previous: Option<Arc<Cache>>) -> App {
    let Some(cache) = previous else {
        return original;
    };
    let restore = || -> Result<App> {
        let exact = cache.base == original.source_text;
        let cached = effective_text(&cache)?;
        let effective = if exact {
            cached
        } else {
            let base = astra_platform::config_migration::core(&original.source_text)?;
            astra_convert::subscription::restore(&base, &cached)?
        };
        let routing = (!original.routing_text.is_empty()).then(|| original.routing_text.clone());
        let mut app = App::from_texts(config, effective.clone(), routing)?;
        if exact && effective == cache.effective {
            app.source_text = original.source_text.clone();
            app.subscription_cache = Some(cache.clone());
        } else {
            Cache::new(original.source_text.clone(), effective, &app).attach(&mut app);
        }
        Ok(app)
    };
    match restore() {
        Ok(app) => {
            tracing::info!("validated subscription cache loaded");
            app
        }
        Err(error) => {
            tracing::warn!(
                error = %astra_convert::subscription::diagnostics::error(&error),
                "subscription cache validation failed"
            );
            original
        }
    }
}

pub(crate) async fn prepare_update(
    config: &Path,
    current: Arc<App>,
    source: &str,
    mut settings: Subscription,
) -> Result<Option<App>> {
    use anyhow::Context;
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
        let previous = current
            .subscription_cache
            .as_ref()
            .map_or(current.source_text.as_str(), |cache| cache.effective.as_str());
        let effective = astra_platform::config_migration::core(previous)?;
        let text = astra_convert::subscription::merge_named(
            &effective, &converted.core, &mut settings, &source,
        )
        .context("merge subscription with local configuration")?;
        if text == previous {
            return Ok(None);
        }
        let routing = (!current.routing_text.is_empty()).then(|| current.routing_text.clone());
        let mut app = App::from_texts(&config, text.clone(), routing)
            .context("validate merged subscription configuration")?;
        Cache::new(current.source_text.clone(), text, &app).attach(&mut app);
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
    use anyhow::Context;
    let Some(cache) = app.subscription_cache.as_ref() else {
        return Ok(false);
    };
    if cache.saved.load(Ordering::Relaxed) {
        return Ok(false);
    }
    let config = config.to_owned();
    let cache = cache.clone();
    tokio::task::spawn_blocking(move || save(&config, &cache))
        .await
        .context("subscription cache worker failed")??;
    Ok(true)
}

fn save(config: &Path, cache: &Cache) -> Result<()> {
    let data = serde_json::to_vec(cache)?;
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
    cache.saved.store(true, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
#[path = "test/subscription_test.rs"]
mod tests;
