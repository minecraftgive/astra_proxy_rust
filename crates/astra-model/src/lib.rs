//! Pure shared domain models. No I/O, runtime, or application dependencies.
use serde::{Deserialize, Serialize};
pub mod chain;
pub mod config;
pub mod groups;
pub mod network_analysis;
pub mod network_path;
pub mod network_state;
pub mod network_tls;
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Hash, PartialEq, Eq)]
pub enum Network {
    Tcp,
    Udp,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Hash, PartialEq, Eq)]
pub enum Inbound {
    Socks5,
    HttpConnect,
    Tun,
    Tproxy,
    Redirect,
    Mixed,
    ProcessCapture,
}

#[derive(Debug, Clone, Serialize, Deserialize, Hash, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteRequest {
    /// Observed real destination retained alongside a DNS/SNI hostname.
    /// Synthetic Fake IP addresses must never populate this field.
    #[serde(default)]
    pub destination_ip: Option<std::net::IpAddr>,
    pub target: Target,
    pub network: Network,
    pub inbound: Inbound,
    pub process: Option<ProcessInfo>,
}

/// Observed socket owner, supplied by the local proxy, never by client headers.
#[derive(Debug, Clone, Serialize, Deserialize, Hash, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum RouteAction {
    Direct,
    Block,
    Proxy(String),
}

pub mod document;

pub fn is_fake_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let octets = v4.octets();
            octets[0] == 198 && (octets[1] == 18 || octets[1] == 19)
        }
        std::net::IpAddr::V6(_) => false,
    }
}

pub mod control;
pub mod logging;
pub mod nettool;
pub mod runtime;

pub mod diagnostics;
pub mod recovery;

pub mod monitor;
pub mod observe;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionNodes {
    pub url: String,
    pub tags: Vec<String>,
}
