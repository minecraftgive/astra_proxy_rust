//! Isolated network diagnostics (DNS, TCP, ICMP, HTTP/HTTPS, traceroute) pinned to one egress.
mod detailed;
#[path = "http.rs"]
mod http_probe;
mod path_probe;
pub use detailed::run_context as run_detailed_context;

pub(crate) use anyhow::{bail, ensure, Context, Result};
pub(crate) use astra_model::{
    nettool::{Egress, Event, Probe, Request, Summary, MAX_COUNT},
    Target,
};
pub(crate) use hickory_proto::{op::Message, rr::RecordType};
pub(crate) use std::{
    net::{IpAddr, SocketAddr},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio_rustls::rustls::{self, pki_types::ServerName, RootCertStore};

pub(crate) fn tls_connector(
    http_alpn: bool,
    #[cfg(test)] test_roots: Option<&Arc<RootCertStore>>,
) -> Result<tokio_rustls::TlsConnector> {
    #[cfg(test)]
    if let Some(roots) = test_roots {
        let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots.as_ref().clone())
        .with_no_client_auth();
        if http_alpn {
            config.alpn_protocols = vec![b"http/1.1".to_vec()];
        }
        return Ok(Arc::new(config).into());
    }

    static BASE: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    static HTTP: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    let slot = if http_alpn { &HTTP } else { &BASE };
    if let Some(config) = slot.get() {
        return Ok(config.clone().into());
    }
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    if http_alpn {
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
    }
    let config = Arc::new(config);
    let _ = slot.set(config.clone());
    Ok(config.into())
}

pub(crate) async fn connect_tls<S>(
    name: &str,
    stream: S,
    http_alpn: bool,
    #[cfg(test)] test_roots: Option<&Arc<RootCertStore>>,
) -> Result<tokio_rustls::client::TlsStream<S>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let server_name = ServerName::try_from(name.to_owned()).context("Invalid TLS server name")?;
    let connector = tls_connector(
        http_alpn,
        #[cfg(test)]
        test_roots,
    )?;
    connector
        .connect(server_name, stream)
        .await
        .context("TLS verification/handshake failed")
}

pub fn validate(request: &Request) -> Result<()> {
    ensure!(
        (1..=MAX_COUNT).contains(&request.count),
        "count must be 1–{MAX_COUNT}"
    );
    ensure!(
        (100..=30_000).contains(&request.timeout_ms),
        "timeout must be 100–30000 ms"
    );
    ensure!(
        request.interval_ms <= 10_000,
        "interval must be at most 10000 ms"
    );
    match &request.probe {
        Probe::Dns { name, record, .. } => {
            ensure!(!name.trim().is_empty(), "DNS name is empty");
            record_type(record)?;
        }
        Probe::Tcp { host, port } => {
            ensure!(!host.trim().is_empty(), "TCP host is empty");
            ensure!(*port != 0, "TCP port must be nonzero");
        }
        Probe::Icmp { host } => ensure!(!host.trim().is_empty(), "ICMP host is empty"),
        _ => {}
    }
    if let Egress::Interface(name) = &request.egress {
        ensure!(
            !name.is_empty() && !name.contains('\0'),
            "invalid interface"
        );
    }
    Ok(())
}

pub(crate) fn millis(duration: Duration) -> f64 {
    (duration.as_micros() as f64 / 1000.0 * 100.0).round() / 100.0
}

/// Peer-provided text (DNS data, proxy errors) must stay one bounded line.
pub(crate) fn clean(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transport {
    Udp,
    Tcp,
    Tls,
}

pub(crate) fn record_type(text: &str) -> Result<RecordType> {
    let text = text.trim().to_ascii_uppercase();
    let text = if text.is_empty() { "A".into() } else { text };
    text.parse::<RecordType>()
        .ok()
        .filter(|kind| !matches!(kind, RecordType::Unknown(_)))
        .with_context(|| format!("unknown DNS record type {text}"))
}

/// `[udp|tcp|tls://]host[:port]`; IPv6 literals need brackets when a port is given.
pub(crate) fn parse_server(text: &str) -> Result<(Transport, bool, String, u16)> {
    let text = text.trim();
    let text = if text.is_empty() { "1.1.1.1" } else { text };
    let (transport, explicit, rest) = match text.split_once("://") {
        Some((scheme, rest)) => (
            match scheme.to_ascii_lowercase().as_str() {
                "udp" => Transport::Udp,
                "tcp" => Transport::Tcp,
                "tls" | "dot" => Transport::Tls,
                other => bail!("unsupported DNS scheme {other}; use udp, tcp or tls"),
            },
            true,
            rest,
        ),
        None => (Transport::Udp, false, text),
    };
    let rest = rest.trim_end_matches('/');
    let default = if transport == Transport::Tls { 853 } else { 53 };
    if let Ok(ip) = rest.parse::<IpAddr>() {
        return Ok((transport, explicit, ip.to_string(), default));
    }
    if let Ok(address) = rest.parse::<SocketAddr>() {
        return Ok((
            transport,
            explicit,
            address.ip().to_string(),
            address.port(),
        ));
    }
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => {
            (host, port.parse().context("invalid DNS server port")?)
        }
        _ => (rest, default),
    };
    let host = host.trim_matches(['[', ']']);
    ensure!(!host.is_empty() && port != 0, "invalid DNS server {text}");
    Ok((transport, explicit, host.to_owned(), port))
}

pub(crate) fn answers(reply: &Message) -> String {
    let code = reply.metadata.response_code;
    let records: Vec<String> = reply
        .answers
        .iter()
        .map(|record| format!("{} {}", record.data.record_type(), record.data))
        .collect();
    if records.is_empty() {
        return format!("{code} · no answers");
    }
    let shown = records.len().min(8);
    let mut text = format!("{code} · {}", records[..shown].join(" · "));
    if records.len() > shown {
        text.push_str(&format!(" · +{} more", records.len() - shown));
    }
    text
}

#[cfg(test)]
#[path = "test/nettool_test.rs"]
mod tests;
