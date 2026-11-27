//! "完整检查": a fixed set of probes run as one backend batch, so the shared
//! analysis rules (DNS differences, IPv4 vs IPv6 exit) have the evidence they
//! compare. No rules run here.
use astra_ipc::management::v2::{
    NetworkBatchProject, NetworkBatchRequest, NetworkDiagnosticsRequest,
};
use astra_model::nettool::{AddressFamily, Egress, Probe, Request};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Run DNS a second time; required for the difference rules.
    pub compare_rounds: bool,
    /// Add an IPv6 HTTPS exit observation beside the IPv4 one.
    pub dual_stack: bool,
}

pub const DNS_NAME: &str = "example.com";
pub const HTTP_URL: &str = "https://example.com/";
pub const PUBLIC_IP_URL: &str = "https://api.ipify.org?format=json";
pub const PUBLIC_IP6_URL: &str = "https://api64.ipify.org?format=json";

fn request(egress: &Egress, probe: Probe, resolver: &Option<String>) -> NetworkDiagnosticsRequest {
    let mut request: NetworkDiagnosticsRequest = Request {
        config: String::new(),
        egress: egress.clone(),
        probe,
        count: 1,
        interval_ms: 200,
        timeout_ms: 10_000,
    }
    .into();
    request.resolver = resolver.clone();
    request
}

/// Fixed probes for one path. Proxy paths only carry TCP-based DNS, so DNS
/// uses TCP and DoH endpoints that every supported path accepts.
fn path_probes(
    egress: &Egress,
    resolver: &Option<String>,
    options: &Options,
) -> Vec<(&'static str, NetworkDiagnosticsRequest)> {
    let mut projects = vec![
        (
            "dns-tcp",
            request(
                egress,
                Probe::Dns {
                    name: DNS_NAME.into(),
                    record: "A".into(),
                    server: "tcp://1.1.1.1:53".into(),
                },
                resolver,
            ),
        ),
        (
            "dns-doh",
            request(
                egress,
                Probe::Dns {
                    name: DNS_NAME.into(),
                    record: "A".into(),
                    server: "https://1.1.1.1/dns-query".into(),
                },
                resolver,
            ),
        ),
        (
            "http",
            request(
                egress,
                Probe::Http {
                    url: HTTP_URL.into(),
                    method: "HEAD".into(),
                },
                resolver,
            ),
        ),
    ];
    let mut ip4 = request(
        egress,
        Probe::HttpsIp {
            url: PUBLIC_IP_URL.into(),
        },
        resolver,
    );
    ip4.family = Some(AddressFamily::Ipv4);
    projects.push(("ip4", ip4));
    if options.dual_stack {
        let mut ip6 = request(
            egress,
            Probe::HttpsIp {
                url: PUBLIC_IP6_URL.into(),
            },
            resolver,
        );
        ip6.family = Some(AddressFamily::Ipv6);
        projects.push(("ip6", ip6));
    }
    projects
}

/// `comparison` adds a second path (at most two user paths).
pub fn build(
    primary: &Egress,
    comparison: Option<&Egress>,
    resolver: Option<String>,
    options: &Options,
) -> Result<NetworkBatchRequest, String> {
    if comparison == Some(primary) {
        return Err("对照出口与主出口相同；请选择另一个出口或关闭对照".into());
    }
    let mut projects = vec![];
    for (path, egress) in std::iter::once(("a", primary)).chain(comparison.map(|e| ("b", e))) {
        for (name, request) in path_probes(egress, &resolver, options) {
            projects.push(NetworkBatchProject {
                id: format!("{path}-{name}"),
                path_id: format!("path-{path}"),
                request,
            });
        }
    }
    Ok(NetworkBatchRequest {
        projects,
        comparison: options.compare_rounds,
    })
}
