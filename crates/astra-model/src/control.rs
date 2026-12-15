//! Core management data contract, separate from transport.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
#[derive(Debug, Serialize, Deserialize)]
pub enum Command {
    Status,
    Stop,
    Reload {
        path: Option<PathBuf>,
    },
    SetLogLevel(crate::logging::LogLevel),
    GetConfig,
    ExplainRoute(crate::RouteRequest),
    UpdateSubscriptions,
    Runtime(crate::runtime::Command),
    Session,
    WatchRuntime {
        interval_ms: u64,
    },
    Identity,
    CommitService {
        boot_id: String,
    },
    StopIdentified {
        boot_id: String,
        force: bool,
    },
    Monitor,
    FakeIpLookup {
        expected_boot_id: String,
        addresses: Vec<std::net::IpAddr>,
    },
    /// JSON telemetry extension.
    RuntimeTelemetry {
        expected_boot_id: String,
    },
    WatchTelemetry {
        interval_ms: u64,
    },
    InspectConnection {
        connection_id: u64,
    },
    Capabilities,
    WatchTelemetryStream {
        subscription: Subscription,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Response {
    Status(Status),
    Config(Result<ConfigSnapshot, String>),
    Explanation(Result<RouteExplanation, String>),
    Runtime(Result<crate::runtime::Snapshot, String>),
    Identity(Identity),
    Monitor(Result<crate::monitor::InternalSnapshot, String>),
    FakeIpLookup(FakeIpLookupResponse),
    RuntimeTelemetry(Result<String, String>),
    Telemetry(Result<crate::runtime::TelemetryFrame, String>),
    ConnectionInspection(Result<ConnectionInspection, String>),
}

/// A process number alone is never a durable process identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub started: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub version: u16,
    pub boot_id: String,
    pub process: ProcessIdentity,
    pub applied: Option<Applied>,
}

mod fake_ip;
pub use fake_ip::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteExplanation {
    pub api_version: u16,
    pub pid: u32,
    pub revision: u64,
    pub config: PathBuf,
    pub request: crate::RouteRequest,
    pub action: crate::RouteAction,
    pub path: String,
    pub default_action: String,
    pub condition: Option<(String, String)>,
    #[serde(default)]
    pub rule_number: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionInspection {
    pub pid: u32,
    pub boot_id: String,
    pub connection: crate::runtime::Connection,
    pub fake_ip: Option<std::net::IpAddr>,
    pub real_destination: Option<String>,
    pub original_domain: Option<String>,
    pub rule_number: Option<usize>,
    pub rule_summary: Option<String>,
    pub condition: Option<(String, String)>,
    pub chain: Option<crate::runtime::ChainPath>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigFileSnapshot {
    pub path: PathBuf,
    pub text: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ConfigSnapshot {
    pub api_version: u16,
    pub pid: u32,
    pub path: PathBuf,
    pub text: String,
    #[serde(default)]
    pub routing_text: Option<String>,
    #[serde(default)]
    pub node_files: Vec<ConfigFileSnapshot>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub api_version: u16,
    #[serde(default)]
    pub expected_boot_id: Option<String>,
    pub command: Command,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Status {
    pub api_version: u16,
    pub pid: u32,
    pub uptime_secs: u64,
    pub error: Option<String>,
    pub applied: Option<Applied>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applied {
    pub path: PathBuf,
    pub digest: u64,
}

pub const TYPED_STREAM_VERSION: u16 = 2;

pub mod topics {
    pub const CONNECTIONS: u8 = 1;
    pub const DNS: u8 = 2;
    pub const GROUPS: u8 = 4;
    pub const OVERVIEW: u8 = 8;
    pub const MONITOR: u8 = 16;
    pub const PROCESS: u8 = 32;
    pub const FULL: u8 = 63;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscription {
    pub id: u64,
    pub interval_ms: u64,
    pub topics: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamCommand {
    UpdateSubscription(Subscription),
    Resync,
    Unsubscribe,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TelemetryBaseline {
    pub view: crate::runtime::RuntimeView,
    pub process: crate::runtime::ProcessMetrics,
    pub upload_bps: u64,
    pub download_bps: u64,
    pub sampled_at_ms: u64,
    pub applied: Option<Applied>,
    pub internal: Option<crate::monitor::InternalSnapshot>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyedDelta<K, V> {
    pub order: Option<Vec<K>>,
    pub upserted: Vec<V>,
    pub removed: Vec<K>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotDelta {
    pub pid: Option<u32>,
    pub mode: Option<crate::runtime::Mode>,
    pub system_proxy: Option<bool>,
    pub tun: Option<bool>,
    pub allow_lan: Option<bool>,
    pub upload: Option<u64>,
    pub download: Option<u64>,
    pub proxy_upload: Option<u64>,
    pub proxy_download: Option<u64>,
    pub active: Option<usize>,
    pub total: Option<u64>,
    pub truncated: Option<bool>,
    pub connections: Option<KeyedDelta<u64, crate::runtime::Connection>>,
    pub groups: Option<KeyedDelta<String, crate::runtime::Group>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryFieldsDelta {
    pub host_boot_id: Option<String>,
    pub active_generation: Option<Option<u64>>,
    pub ingress_paused: Option<bool>,
    pub sample_sequence: Option<u64>,
    pub sample_elapsed_ms: Option<u64>,
    pub sample_age_ms: Option<u64>,
    pub coverage: Option<crate::runtime::Coverage>,
    pub generations: Option<Vec<crate::runtime::GenerationTelemetry>>,
    pub connection_generations: Option<std::collections::BTreeMap<u64, u64>>,
    pub traffic: Option<Option<Box<crate::runtime::TrafficTelemetry>>>,
    pub dns_truncated: Option<bool>,
    pub dns_records: Option<KeyedDelta<(String, u64), crate::runtime::DnsQuery>>,
    pub dns_cleared: bool,
    pub dns_resolver: Option<Option<Box<crate::runtime::DnsResolverStatus>>>,
    pub egress: Option<Option<Box<crate::runtime::EgressStatus>>>,
    pub chains: Option<Option<Box<crate::runtime::ChainTelemetry>>>,
    pub top_hosts: Option<Vec<(String, usize, u64, u64)>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TelemetryDelta {
    pub snapshot: Option<SnapshotDelta>,
    pub telemetry: Option<TelemetryFieldsDelta>,
    pub process: Option<crate::runtime::ProcessMetrics>,
    pub upload_bps: Option<u64>,
    pub download_bps: Option<u64>,
    pub sampled_at_ms: u64,
    pub applied: Option<Option<Applied>>,
    pub internal: Option<Option<crate::monitor::InternalSnapshot>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TypedStreamPayload {
    Snapshot(Box<TelemetryBaseline>),
    Delta(Box<TelemetryDelta>),
    Reset(Box<TelemetryBaseline>),
    Heartbeat,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypedStreamFrame {
    pub version: u16,
    pub boot_id: String,
    pub subscription: u64,
    pub sequence: u64,
    pub elapsed_ms: u64,
    pub payload: TypedStreamPayload,
}
