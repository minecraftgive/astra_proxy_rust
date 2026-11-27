//! Bounded evidence from HTTP diagnostic transactions.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HttpTimings {
    /// Combined preparation, resolution, transport connect and proxy handshake.
    pub connect_ms: f64,
    /// Direct target DNS or proxy-entry DNS; remote target DNS is in proxy handshake.
    pub dns_ms: f64,
    pub transport_connect_ms: f64,
    pub proxy_handshake_ms: Option<f64>,
    pub tls_ms: Option<f64>,
    pub response_headers_ms: f64,
    pub body_ms: f64,
    pub total_ms: f64,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HttpDetail {
    Response {
        hop: u32,
        /// Origin only; paths, userinfo and query parameters are never exported.
        service: String,
        method: String,
        status: u16,
        version: String,
        timings: HttpTimings,
        header_bytes: u32,
        preview_bytes: u32,
        body_truncated: bool,
        headers_redacted: bool,
        preview_redacted: bool,
    },
    Headers {
        hop: u32,
        status: u16,
        version: String,
        headers: Vec<HttpHeader>,
    },
    Preview {
        hop: u32,
        offset: u32,
        text: String,
    },
    Redirect {
        hop: u32,
        from: String,
        to: String,
        followed: bool,
        reason: String,
    },
    Failure {
        /// None when the enclosing attempt deadline interrupted a pending hop.
        hop: Option<u32>,
        phase: String,
        message: String,
    },
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HttpHeader {
    pub name: String,
    pub value: String,
}
