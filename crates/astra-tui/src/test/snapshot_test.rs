//! Comprehensive `TestBackend` snapshot suite and redesign acceptance tests (DESIGN.md §8).
use super::*;
use crate::client::layout::PageId;
use crate::client::preferences::{Accent, ColorDepth, Density, NavStyle, ThemeId};
use crate::client::state::{Prompt, UiEvent, UiEventLevel};
use crate::i18n::{self, Language};
use astra_ipc::management::v2::{
    DryRunOutcome, DualExitStatus, EffectKind, ExitEndpointInfo, HealthCheckItem, HealthReport,
    HealthSeverity, InstanceDetails, MonitorSnapshot, NodeSourceInfo, NodeSourceKind,
};
use astra_model::control::RouteExplanation;
use astra_model::monitor::{InternalSnapshot, Metric, MetricKind};
use astra_model::runtime::{
    Connection, DnsQuery, DnsQueryLog, DnsResolverStatus, DnsServer, Group, Member, Mode,
    NodeTraffic, ProcessMetrics, RuntimeTelemetry, RuntimeView, Snapshot, TrafficTelemetry,
};
use astra_model::{ProcessInfo, RouteAction};
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use ratatui::Terminal;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static LANG_LOCK: Mutex<()> = Mutex::new(());

const SNAPSHOT_DIR: &str =
    "/Users/Nothing/.gemini/antigravity/brain/1339d764-56af-4c91-ad9f-6274b94adbef/design/snapshots/tui";

fn populated_ui() -> Ui {
    let mut ui = Ui::new();
    ui.forced_unicode = Some(true);
    ui.detected_colors = Some(u16::MAX);
    ui.client.preferences.theme = ThemeId::Dark;
    ui.client.preferences.accent = Accent::Indigo;
    ui.client.preferences.density = Density::Auto;
    ui.client.preferences.nav_style = NavStyle::Auto;
    ui.client.preferences.colors = ColorDepth::TrueColor;
    ui.client.preferences.transparent_background = true;

    ui.client.rows = vec![
        Row {
            instance: Instance {
                name: "home-core".into(),
                config: PathBuf::from("/Users/demo/.config/astra/home-core.toml"),
            },
            pid: Some(4182),
            state: "Running".into(),
            uptime: 18_420,
            changed: false,
        },
        Row {
            instance: Instance {
                name: "work-core".into(),
                config: PathBuf::from("/Users/demo/.config/astra/work-core.toml"),
            },
            pid: None,
            state: "Stopped".into(),
            uptime: 0,
            changed: false,
        },
    ];
    ui.client.selected_profile = 0;

    ui.client.details.insert(
        "home-core".into(),
        InstanceDetails {
            auto_start: true,
            listeners: vec![
                "mixed 127.0.0.1:7890".into(),
                "socks5 127.0.0.1:7891".into(),
                "dns 127.0.0.1:1053".into(),
            ],
            outbounds: vec![
                "hk-02-vless".into(),
                "hk-01-vless".into(),
                "jp-01-hy2".into(),
                "sg-01-ss".into(),
                "us-01-trojan".into(),
                "eu-01-tuic".into(),
            ],
            outbound_count: 6,
            rules: 6,
            runtime_supported: true,
            diagnostics_supported: true,
            explanation_supported: true,
            ..Default::default()
        },
    );
    ui.client.details.insert(
        "work-core".into(),
        InstanceDetails {
            auto_start: false,
            listeners: vec!["mixed 127.0.0.1:8890".into()],
            outbound_count: 3,
            rules: 12,
            ..Default::default()
        },
    );

    let mut node_traffic = BTreeMap::new();
    node_traffic.insert(
        "hk-02-vless".into(),
        NodeTraffic {
            session: 2_480_000_000,
            hour: 620_000_000,
            day: 5_100_000_000,
            week: 28_400_000_000,
            month: 94_000_000_000,
            persist: 94_000_000_000,
        },
    );
    node_traffic.insert(
        "jp-01-hy2".into(),
        NodeTraffic {
            session: 840_000_000,
            hour: 210_000_000,
            day: 1_900_000_000,
            week: 9_200_000_000,
            month: 31_000_000_000,
            persist: 31_000_000_000,
        },
    );
    node_traffic.insert(
        "us-01-trojan".into(),
        NodeTraffic {
            session: 320_000_000,
            hour: 95_000_000,
            day: 710_000_000,
            week: 3_400_000_000,
            month: 12_000_000_000,
            persist: 12_000_000_000,
        },
    );
    node_traffic.insert(
        "DIRECT".into(),
        NodeTraffic {
            session: 185_000_000,
            hour: 42_000_000,
            day: 420_000_000,
            week: 2_100_000_000,
            month: 8_900_000_000,
            persist: 8_900_000_000,
        },
    );

    let snapshot = Snapshot {
        pid: 4182,
        mode: Mode::Rule,
        system_proxy: true,
        tun: false,
        allow_lan: false,
        upload: 482_344_960,
        download: 3_435_973_836,
        proxy_upload: 420_000_000,
        proxy_download: 3_120_000_000,
        active: 214,
        total: 9812,
        truncated: true,
        connections: vec![
            Connection {
                id: 101,
                source: Some("127.0.0.1:51420".into()),
                host: "api.github.com".into(),
                port: 443,
                network: "tcp".into(),
                inbound: "mixed".into(),
                outbound: "hk-02-vless".into(),
                upload: 124_800,
                download: 1_840_200,
                elapsed_ms: 82_000,
                process: Some(ProcessInfo {
                    pid: 8821,
                    name: "cargo".into(),
                    path: "/usr/local/bin/cargo".into(),
                }),
            },
            Connection {
                id: 102,
                source: Some("127.0.0.1:51422".into()),
                host: "claude.ai".into(),
                port: 443,
                network: "tcp".into(),
                inbound: "mixed".into(),
                outbound: "us-01-trojan".into(),
                upload: 64_200,
                download: 912_400,
                elapsed_ms: 41_000,
                process: Some(ProcessInfo {
                    pid: 4410,
                    name: "Arc".into(),
                    path: "/Applications/Arc.app".into(),
                }),
            },
            Connection {
                id: 103,
                source: Some("127.0.0.1:51438".into()),
                host: "www.youtube.com".into(),
                port: 443,
                network: "udp".into(),
                inbound: "mixed".into(),
                outbound: "jp-01-hy2".into(),
                upload: 210_000,
                download: 18_420_000,
                elapsed_ms: 215_000,
                process: Some(ProcessInfo {
                    pid: 4410,
                    name: "Arc".into(),
                    path: "/Applications/Arc.app".into(),
                }),
            },
            Connection {
                id: 104,
                source: Some("127.0.0.1:51441".into()),
                host: "registry.npmjs.org".into(),
                port: 443,
                network: "tcp".into(),
                inbound: "mixed".into(),
                outbound: "DIRECT".into(),
                upload: 18_400,
                download: 540_000,
                elapsed_ms: 12_000,
                process: Some(ProcessInfo {
                    pid: 9102,
                    name: "node".into(),
                    path: "/usr/local/bin/node".into(),
                }),
            },
            Connection {
                id: 105,
                source: Some("127.0.0.1:51449".into()),
                host: "ads.tracker.example".into(),
                port: 443,
                network: "tcp".into(),
                inbound: "mixed".into(),
                outbound: "REJECT".into(),
                upload: 512,
                download: 0,
                elapsed_ms: 2_000,
                process: Some(ProcessInfo {
                    pid: 4410,
                    name: "Arc".into(),
                    path: "/Applications/Arc.app".into(),
                }),
            },
        ],
        groups: vec![
            Group {
                name: "PROXY".into(),
                mode: "select".into(),
                selected: Some("HK Auto".into()),
                testing: false,
                members: vec![
                    Member {
                        name: "HK Auto".into(),
                        delay_ms: Some(48),
                        alive: Some(true),
                    },
                    Member {
                        name: "hk-02-vless".into(),
                        delay_ms: Some(48),
                        alive: Some(true),
                    },
                    Member {
                        name: "jp-01-hy2".into(),
                        delay_ms: Some(218),
                        alive: Some(true),
                    },
                    Member {
                        name: "us-01-trojan".into(),
                        delay_ms: Some(540),
                        alive: Some(true),
                    },
                    Member {
                        name: "eu-01-tuic".into(),
                        delay_ms: None,
                        alive: Some(false),
                    },
                    Member {
                        name: "sg-01-ss".into(),
                        delay_ms: None,
                        alive: None,
                    },
                ],
            },
            Group {
                name: "HK Auto".into(),
                mode: "auto".into(),
                selected: Some("hk-02-vless".into()),
                testing: false,
                members: vec![
                    Member {
                        name: "hk-02-vless".into(),
                        delay_ms: Some(48),
                        alive: Some(true),
                    },
                    Member {
                        name: "hk-01-vless".into(),
                        delay_ms: Some(64),
                        alive: Some(true),
                    },
                ],
            },
            Group {
                name: "Streaming".into(),
                mode: "select".into(),
                selected: Some("jp-01-hy2".into()),
                testing: false,
                members: vec![
                    Member {
                        name: "jp-01-hy2".into(),
                        delay_ms: Some(218),
                        alive: Some(true),
                    },
                    Member {
                        name: "hk-02-vless".into(),
                        delay_ms: Some(48),
                        alive: Some(true),
                    },
                ],
            },
            Group {
                name: "AI".into(),
                mode: "select".into(),
                selected: Some("us-01-trojan".into()),
                testing: false,
                members: vec![
                    Member {
                        name: "us-01-trojan".into(),
                        delay_ms: Some(540),
                        alive: Some(true),
                    },
                    Member {
                        name: "jp-01-hy2".into(),
                        delay_ms: Some(218),
                        alive: Some(true),
                    },
                ],
            },
        ],
    };

    let telemetry = RuntimeTelemetry {
        host_boot_id: "boot-test-1".into(),
        traffic: Some(Box::new(TrafficTelemetry {
            nodes: Some(node_traffic),
            history_error: None,
            selected_node: Some("hk-02-vless".into()),
        })),
        dns: Some(Box::new(DnsQueryLog {
            records: vec![
                DnsQuery {
                    resolver: "r1".into(),
                    id: 1,
                    timestamp_ms: 1_734_260_000_000,
                    domain: "api.github.com".into(),
                    query_type: "A".into(),
                    source: "fake-ip".into(),
                    upstream: Some("https://dns.google/dns-query".into()),
                    status: "NOERROR".into(),
                    answers: vec!["198.18.0.14".into()],
                    answers_truncated: false,
                    duration_us: 320,
                    error: None,
                },
                DnsQuery {
                    resolver: "r1".into(),
                    id: 2,
                    timestamp_ms: 1_734_259_998_000,
                    domain: "claude.ai".into(),
                    query_type: "AAAA".into(),
                    source: "upstream".into(),
                    upstream: Some("tls://1.1.1.1:853".into()),
                    status: "NOERROR".into(),
                    answers: vec!["2606:4700::6812:201".into()],
                    answers_truncated: false,
                    duration_us: 38_000,
                    error: None,
                },
                DnsQuery {
                    resolver: "r1".into(),
                    id: 3,
                    timestamp_ms: 1_734_259_995_000,
                    domain: "registry.npmjs.org".into(),
                    query_type: "A".into(),
                    source: "cache".into(),
                    upstream: Some("udp://223.5.5.5:53".into()),
                    status: "NOERROR".into(),
                    answers: vec!["104.16.25.34".into()],
                    answers_truncated: false,
                    duration_us: 1_200,
                    error: None,
                },
                DnsQuery {
                    resolver: "r1".into(),
                    id: 4,
                    timestamp_ms: 1_734_259_990_000,
                    domain: "nx.invalid.local".into(),
                    query_type: "A".into(),
                    source: "upstream".into(),
                    upstream: Some("udp://223.5.5.5:53".into()),
                    status: "NXDOMAIN".into(),
                    answers: vec![],
                    answers_truncated: false,
                    duration_us: 245_000,
                    error: Some("NXDOMAIN".into()),
                },
            ],
            truncated: false,
        })),
        dns_resolver: Some(Box::new(DnsResolverStatus {
            enabled: true,
            fake_ip: true,
            ipv6: true,
            respect_rules: true,
            listen: vec!["127.0.0.1:1053".parse().unwrap()],
            proxy_nameserver: vec![
                DnsServer {
                    address: "https://dns.google/dns-query".into(),
                    transport: "DoH".into(),
                },
                DnsServer {
                    address: "tls://1.1.1.1:853".into(),
                    transport: "DoT".into(),
                },
            ],
            fallback: vec![],
            direct_nameserver: vec![DnsServer {
                address: "udp://223.5.5.5:53".into(),
                transport: "UDP".into(),
            }],
            policy_count: 2,
        })),
        ..Default::default()
    };

    ui.client.accept_runtime_view(
        "home-core".into(),
        RuntimeView {
            snapshot,
            telemetry: Some(telemetry),
        },
    );
    ui.client.runtime.rates_valid = true;
    ui.client.runtime.rates = [145_408, 1_887_436];
    ui.client.runtime.process_metrics = Some(ProcessMetrics {
        cpu_percent: Some(2.4),
        rss_bytes: Some(50_331_648),
        vms_bytes: Some(412_000_000),
    });
    ui.client.runtime.dual_exit = Some(DualExitStatus {
        instance: "home-core".into(),
        probing: false,
        sampled_at_ms: 1_734_260_000_000,
        direct: Some(ExitEndpointInfo {
            ip: Some("198.51.100.8".into()),
            country: Some("CN".into()),
            city: Some("Shanghai".into()),
            region: None,
            latency_ms: Some(19),
            error: None,
        }),
        proxy: Some(ExitEndpointInfo {
            ip: Some("203.0.113.42".into()),
            country: Some("HK".into()),
            city: Some("Hong Kong".into()),
            region: None,
            latency_ms: Some(48),
            error: None,
        }),
        error: None,
    });
    for i in 0..24u64 {
        ui.client.runtime.history[0].push_back(40_000 + ((i * 19_000) % 180_000));
        ui.client.runtime.history[1].push_back(420_000 + ((i * 210_000) % 1_900_000));
    }

    // Node sources
    ui.client.node_sources = vec![
        NodeSourceInfo {
            path: PathBuf::from("/Users/demo/.config/astra/home-core.nodes.toml"),
            relative_or_name: "home-core.nodes.toml".into(),
            kind: NodeSourceKind::Companion,
            exists: true,
            writable: true,
            outbound_count: 6,
            subscription_url: None,
        },
        NodeSourceInfo {
            path: PathBuf::from("/Users/demo/.config/astra/airport.nodes.toml"),
            relative_or_name: "airport.nodes.toml".into(),
            kind: NodeSourceKind::External,
            exists: true,
            writable: true,
            outbound_count: 24,
            subscription_url: Some("https://sub.example.org/clash".into()),
        },
    ];

    // Routing rules editor + debounced DryRunOutcome::Applied + ExplainRoute result
    let orig_rules = r#"default_action = "proxy:PROXY"

[[rules]]
kind = "domain_suffix"
value = "github.com"
action = "proxy:PROXY"

[[rules]]
kind = "domain_suffix"
value = "claude.ai"
action = "proxy:AI"

[[rules]]
kind = "domain_keyword"
value = "youtube"
action = "proxy:Streaming"

[[rules]]
kind = "ip_cidr"
value = "10.0.0.0/8"
action = "direct"

[[rules]]
kind = "domain_suffix"
value = "tracker.example"
action = "block"
"#;
    let dirty_rules = format!(
        "{orig_rules}\n[[rules]]\nkind = \"domain_suffix\"\nvalue = \"npmjs.org\"\naction = \"direct\"\n"
    );
    let mut rule_ed = crate::editor::Editor::new_routing("home-core".into(), dirty_rules);
    rule_ed.original = orig_rules.to_owned();
    ui.client.rule_editor = Some(rule_ed);
    ui.client.rules.dry_run.outcome = Some(DryRunOutcome {
        valid: true,
        effect: EffectKind::Applied,
        total_bytes: 512,
        message: "Hot reload ready".into(),
        errors: vec![],
        diffs: vec![],
    });
    ui.client.rules.simulator.input = "api.github.com:443".into();
    ui.client.rules.simulator.result = Some(RouteExplanation {
        api_version: 1,
        pid: 4182,
        revision: 1,
        config: PathBuf::from("/Users/demo/.config/astra/home-core.routing.toml"),
        request: crate::client::explanation::request("api.github.com:443").unwrap(),
        action: RouteAction::Proxy("PROXY".into()),
        path: "rule #1".into(),
        default_action: "proxy:PROXY".into(),
        condition: Some(("domain_suffix".into(), "github.com".into())),
        rule_number: Some(1),
    });

    // Monitor samples
    let mut mon = crate::client::monitor::View::new("home-core".into());
    for i in 0..16u64 {
        mon.accept(MonitorSnapshot {
            sampled_at_ms: 1_734_260_000_000 + i * 1000,
            instance: "home-core".into(),
            pid: Some(4182),
            uptime_secs: 18_400 + i,
            cpu_percent: Some(1.6 + (i % 5) as f64 * 0.4),
            memory_bytes: Some(48_000_000 + i * 250_000),
            virtual_memory_bytes: Some(412_000_000),
            active_connections: Some(190 + (i as u32) * 2),
            total_connections: Some(9_750 + i * 4),
            upload_bytes: Some(480_000_000 + i * 140_000),
            download_bytes: Some(3_400_000_000 + i * 1_800_000),
            internal: Some(InternalSnapshot {
                epoch: "ep-1".into(),
                metrics: vec![
                    Metric {
                        sampled_at_ms: None,
                        name: "dns.cache.hits".into(),
                        value: 14_820,
                        kind: MetricKind::Counter,
                        unit: "req".into(),
                        description: "DNS cache hits".into(),
                    },
                    Metric {
                        sampled_at_ms: None,
                        name: "fakeip.pool.used".into(),
                        value: 312,
                        kind: MetricKind::Gauge,
                        unit: "addrs".into(),
                        description: "Allocated Fake-IPs".into(),
                    },
                    Metric {
                        sampled_at_ms: None,
                        name: "tcp.dial.avg_ms".into(),
                        value: 48,
                        kind: MetricKind::Gauge,
                        unit: "ms".into(),
                        description: "Average dial latency".into(),
                    },
                ],
            }),
            error: None,
        });
    }
    ui.client.overlays.monitor = Some(mon);

    // Health findings
    ui.client.doctor.set_report(HealthReport {
        instance: "home-core".into(),
        sampled_at_ms: 1_734_260_000_000,
        incomplete: false,
        items: vec![
            HealthCheckItem {
                id: "dns.leak".into(),
                title: "Direct DNS fallback points to ISP resolver".into(),
                severity: HealthSeverity::Warn,
                summary: "Direct queries may expose hostnames to local ISP".into(),
                explanation: Some(
                    "Switch direct_nameserver to an encrypted DoH/DoT endpoint for privacy.".into(),
                ),
                category: Some("dns".into()),
                confidence: Some("medium".into()),
                fix_id: Some("dns.use_doh".into()),
                fix_summary: Some("Use DoH 223.5.5.5".into()),
                fix_diff: None,
            },
            HealthCheckItem {
                id: "core.socket".into(),
                title: "Core control socket healthy".into(),
                severity: HealthSeverity::Ok,
                summary: "IPC latency 1.2ms, schema v2".into(),
                explanation: Some("Control socket permissions and handshake verified.".into()),
                category: Some("ipc".into()),
                confidence: None,
                fix_id: None,
                fix_summary: None,
                fix_diff: None,
            },
            HealthCheckItem {
                id: "node.eu01".into(),
                title: "Outbound eu-01-tuic unreachable".into(),
                severity: HealthSeverity::Error,
                summary: "TLS handshake timed out after 5000ms".into(),
                explanation: Some(
                    "Check server address/port or update subscription to refresh credentials.".into(),
                ),
                category: Some("outbound".into()),
                confidence: Some("high".into()),
                fix_id: None,
                fix_summary: None,
                fix_diff: None,
            },
        ],
    });

    // Events
    ui.client.ui_events.push_back(UiEvent {
        timestamp: "03:41:12".into(),
        level: UiEventLevel::Success,
        message: "Switched HK Auto → hk-02-vless (48ms)".into(),
    });
    ui.client.ui_events.push_back(UiEvent {
        timestamp: "03:38:04".into(),
        level: UiEventLevel::Info,
        message: "Group test completed · 5/6 reachable".into(),
    });
    ui.client.ui_events.push_back(UiEvent {
        timestamp: "03:31:50".into(),
        level: UiEventLevel::Warning,
        message: "eu-01-tuic probe failed (timeout)".into(),
    });
    ui.client.ui_events.push_back(UiEvent {
        timestamp: "03:15:00".into(),
        level: UiEventLevel::Success,
        message: "Core home-core started (pid 4182)".into(),
    });

    // Logs viewer
    let mut viewer = crate::logs::Viewer::new(
        "home-core".into(),
        crate::logs::Settings::default(),
    );
    viewer.source = PathBuf::from("/Users/demo/.astra/logs/home-core.log");
    viewer.status = "Streaming".into();
    for line in [
        "03:41:08 INFO  [core] mixed inbound listening on 127.0.0.1:7890",
        "03:41:09 ROUTE [router] api.github.com:443 -> proxy:PROXY (hk-02-vless)",
        "03:41:10 ROUTE [router] claude.ai:443 -> proxy:AI (us-01-trojan)",
        "03:41:11 WARN  [probe] eu-01-tuic dial timeout after 5000ms",
        "03:41:12 INFO  [dns] fake-ip 198.18.0.14 -> api.github.com (0.3ms)",
        "03:41:13 ERROR [outbound] eu-01-tuic handshake failed: unexpected EOF",
    ] {
        viewer.push(line.to_owned());
    }
    ui.client.viewer = Some(viewer);

    ui
}

fn render_to_buffer(ui: &mut Ui, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("test terminal");
    ui.sync_overlays();
    terminal
        .draw(|f| ui.render(f))
        .expect("draw frame");
    terminal.backend().buffer().clone()
}

fn buffer_to_text(buf: &ratatui::buffer::Buffer) -> String {
    let area = buf.area;
    let mut out = String::new();
    for y in area.y..area.bottom() {
        let mut line = String::new();
        let mut x = area.x;
        while x < area.right() {
            if let Some(cell) = buf.cell((x, y)) {
                let sym = cell.symbol();
                line.push_str(sym);
                let step = crate::kit::text::width(sym).max(1) as u16;
                x = x.saturating_add(step);
            } else {
                x += 1;
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

fn write_snapshot(name: &str, text: &str) {
    let dir = Path::new(SNAPSHOT_DIR);
    std::fs::create_dir_all(dir).expect("create snapshot dir");
    std::fs::write(dir.join(format!("{name}.txt")), text).expect("write snapshot file");
}

#[test]
fn capture_all_pages_and_verify_redesign_invariants() {
    let _guard = LANG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    i18n::with_language(Language::English, || {

    let pages = [
        ("overview", PageId::Overview),
        ("proxies", PageId::Proxies),
        ("connections", PageId::Connections),
        ("dns", PageId::Dns),
        ("rules", PageId::Rules),
        ("profiles", PageId::Profiles),
        ("logs", PageId::Logs),
        ("monitor", PageId::Monitor),
        ("diagnostics", PageId::Diagnostics),
        ("settings", PageId::Settings),
    ];

    // 1. Capture all 10 pages at 80×24, 120×40, and 200×50.
    for (slug, page_id) in pages {
        for (w, h) in [(80, 24), (120, 40), (200, 50)] {
            let mut ui = populated_ui();
            ui.client.page = page_id.default_sub_page();
            let buf = render_to_buffer(&mut ui, w, h);
            let txt = buffer_to_text(&buf);
            assert_eq!(buf.area.width, w);
            assert_eq!(buf.area.height, h);
            // Header always contains profile name and traffic arrows.
            assert!(
                txt.contains("home-core"),
                "{slug} {w}x{h} missing active profile in header:\n{txt}"
            );
            assert!(
                txt.contains('↑') && txt.contains('↓'),
                "{slug} {w}x{h} missing traffic rates in header"
            );
            write_snapshot(&format!("{slug}-{w}x{h}"), &txt);
        }
    }

    // 2. Verify truncated Connections footer ("5 / 214 · +209 not shown") per DESIGN.md §1.3.
    {
        let mut ui = populated_ui();
        ui.client.page = PageId::Connections.default_sub_page();
        let txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        assert!(
            txt.contains("5 / 214") && txt.contains("+209"),
            "Connections missing truncated count footer:\n{txt}"
        );
    }

    // 3. Verify Rules dry-run impact bar (EffectKind::Applied -> hot-reload) and 80×24 polish.
    {
        let mut ui = populated_ui();
        ui.client.page = PageId::Rules.default_sub_page();
        let txt120 = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        assert!(
            txt120.contains("will hot-reload") && !txt120.lines().last().unwrap_or("").contains(": Commands"),
            "Rules 120x40 impact bar must drop global hint:\n{txt120}"
        );
        let txt80 = buffer_to_text(&render_to_buffer(&mut ui, 80, 24));
        let status80 = txt80.lines().last().unwrap_or("");
        assert!(
            status80.contains("hot-reload · 0 dropped")
                && status80.contains("Ctrl-S save")
                && status80.contains("Ctrl-Z revert")
                && !status80.contains(": Commands")
                && !status80.contains('…'),
            "Rules 80x24 impact bar must use short whole-entry form without mid-phrase truncation:\n{status80}"
        );
        assert!(
            txt80.contains("proxy:Streaming"),
            "Rules 80x24 Target column must fit proxy:Streaming without truncation:\n{txt80}"
        );
    }

    // 3b. Verify Overview 80x24 & Monitor 80x24 byte formatting and non-truncated labels.
    {
        let mut ui = populated_ui();
        ui.client.page = PageId::Overview.default_sub_page();
        let ov80 = buffer_to_text(&render_to_buffer(&mut ui, 80, 24));
        assert!(
            ov80.contains("460 MB") && ov80.contains("3.2 GB"),
            "Overview byte formatting must follow §3.6 (460 MB / 3.2 GB):\n{ov80}"
        );
        assert!(
            !ov80.contains("Active connectio…"),
            "Overview KPI label must use short 'Connections' on narrow cell:\n{ov80}"
        );

        ui.client.page = PageId::Monitor.default_sub_page();
        let mon80 = buffer_to_text(&render_to_buffer(&mut ui, 80, 24));
        assert!(
            !mon80.contains("Active connecti…"),
            "Monitor MetricCard label must use short 'Connections' on narrow cell:\n{mon80}"
        );
    }

    // 4. Themes & color depths: Light, Nord, High Contrast, ANSI-16, Monochrome.
    {
        let mut ui = populated_ui();
        ui.client.preferences.theme = ThemeId::Light;
        ui.client.preferences.transparent_background = false;
        let txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        write_snapshot("overview-light-120x40", &txt);
    }
    {
        let mut ui = populated_ui();
        ui.client.preferences.theme = ThemeId::Nord;
        ui.client.preferences.transparent_background = false;
        let txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        write_snapshot("overview-nord-120x40", &txt);
    }
    {
        let mut ui = populated_ui();
        ui.client.preferences.theme = ThemeId::Contrast;
        let txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        write_snapshot("overview-contrast-120x40", &txt);
    }
    {
        let mut ui = populated_ui();
        ui.client.preferences.colors = ColorDepth::Ansi16;
        let buf = render_to_buffer(&mut ui, 120, 40);
        for cell in &buf.content {
            assert!(
                !matches!(cell.fg, Color::Rgb(..) | Color::Indexed(_)),
                "ANSI-16 cell leaked RGB/Indexed fg: {:?}",
                cell.fg
            );
            assert!(
                !matches!(cell.bg, Color::Rgb(..) | Color::Indexed(_)),
                "ANSI-16 cell leaked RGB/Indexed bg: {:?}",
                cell.bg
            );
        }
        write_snapshot("overview-ansi16-120x40", &buffer_to_text(&buf));
    }
    {
        let mut ui = populated_ui();
        ui.client.preferences.colors = ColorDepth::Monochrome;
        let buf = render_to_buffer(&mut ui, 120, 40);
        for cell in &buf.content {
            assert_eq!(cell.fg, Color::Reset, "Monochrome leaked fg {:?}", cell.fg);
            assert_eq!(cell.bg, Color::Reset, "Monochrome leaked bg {:?}", cell.bg);
        }
        write_snapshot("overview-mono-120x40", &buffer_to_text(&buf));
    }

    // 5. Narrow (<80) and Too-Small (<60×16) breakpoints.
    {
        let mut ui = populated_ui();
        let txt = buffer_to_text(&render_to_buffer(&mut ui, 72, 24));
        assert!(txt.contains("home-core"));
        write_snapshot("overview-narrow-72x24", &txt);
    }
    {
        let mut ui = populated_ui();
        let txt = buffer_to_text(&render_to_buffer(&mut ui, 50, 14));
        assert!(
            txt.contains("60×16") || txt.contains("too small"),
            "Missing too-small guard:\n{txt}"
        );
        write_snapshot("overview-too-small-50x14", &txt);
    }

    // 6. Direct Core mode: shows DIRECT pill, hides Profiles/Logs/Diagnostics, keeps Settings,
    //    unbinds 's' disconnect (hints omit s start/stop), and Rules shows read-only Route test.
    {
        let mut ui = populated_ui();
        ui.client.direct_core = Some(PathBuf::from("/tmp/astra-core.sock"));
        let txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        assert!(txt.contains("DIRECT"), "Direct Core missing DIRECT badge:\n{txt}");
        assert!(txt.contains("Settings"), "Direct Core must keep Settings:\n{txt}");
        assert!(
            !txt.contains("Profiles") && !txt.contains("Diagnostics"),
            "Direct Core must hide manager-only pages:\n{txt}"
        );
        assert!(
            !txt.contains("s start/stop"),
            "Direct Core Overview hint must not advertise s start/stop:\n{txt}"
        );
        // Pressing 's' in Direct Core mode must NOT disconnect the socket.
        let _ = ui.key(event::KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert!(
            ui.client.direct_core.is_some(),
            "'s' must be unbound in Direct Core mode"
        );
        write_snapshot("overview-direct-120x40", &txt);

        ui.client.page = PageId::Rules.default_sub_page();
        let rules_txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        assert!(
            rules_txt.contains("Route test"),
            "Direct Core Rules must show Route test:\n{rules_txt}"
        );
        assert!(
            !rules_txt.contains("TOML") && !rules_txt.contains("Unsaved"),
            "Direct Core Rules must hide TOML/Diff and Unsaved:\n{rules_txt}"
        );
        write_snapshot("rules-direct-120x40", &rules_txt);

        // Palette in Direct Core shows disabled reason
        ui.palette = Some(shell::Palette::default());
        let pal_txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        write_snapshot("palette-direct-120x40", &pal_txt);
    }

    // 7. Stopped core & Empty zero-profile states.
    {
        let mut ui = populated_ui();
        ui.client.reset_runtime_identity();
        ui.client.runtime.snapshot = None;
        ui.client.rows[0].state = "Stopped".into();
        ui.client.rows[0].pid = None;
        let txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        assert!(txt.contains("Start the core to see live data"));
        write_snapshot("overview-stopped-120x40", &txt);
    }
    {
        let mut ui = Ui::new();
        ui.forced_unicode = Some(true);
        let txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        assert!(txt.contains("No profiles yet"));
        write_snapshot("overview-empty-120x40", &txt);
    }

    // 8. Overlays: Palette, Help, Destructive StopActive dialog, Settings Appearance & Layout.
    {
        let mut ui = populated_ui();
        ui.palette = Some(shell::Palette::default());
        let txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        assert!(txt.contains("Type a command") || txt.contains("Actions") || txt.contains("Pages"));
        write_snapshot("palette-120x40", &txt);
    }
    {
        let mut ui = populated_ui();
        ui.help_scroll = Some(0);
        ui.client.overlays.help_open = true;
        let txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        assert!(txt.contains("Keyboard") || txt.contains("Navigation"));
        write_snapshot("help-120x40", &txt);
    }
    {
        let mut ui = populated_ui();
        ui.prompt(Prompt::StopActive {
            name: "home-core".into(),
            active_connections: 214,
        });
        let txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        assert!(txt.contains("214"));
        write_snapshot("dialog-stop-active-120x40", &txt);
    }
    {
        let mut ui = populated_ui();
        ui.client.page = PageId::Settings.default_sub_page();
        ui.client.settings_category = 1; // Appearance
        let txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        assert!(txt.contains("Preview"));
        write_snapshot("settings-appearance-120x40", &txt);

        ui.client.settings_category = 2; // Layout
        let lay_txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        assert!(lay_txt.contains("Reset layout"));
        write_snapshot("settings-layout-120x40", &lay_txt);
    }

    // 9. Simplified Chinese locale snapshot.
    i18n::with_language(Language::Simplified, || {
        let mut ui = populated_ui();
        let txt = buffer_to_text(&render_to_buffer(&mut ui, 120, 40));
        assert!(txt.contains("概览") && txt.contains("代理") && txt.contains("连接"));
        write_snapshot("overview-zh-cn-120x40", &txt);
    });
    });
}

#[test]
fn single_key_q_does_not_shutdown_and_palette_triggers_work() {
    let mut ui = populated_ui();
    // Shift-Q must NOT open shutdown prompt anymore (DESIGN.md §2.2).
    let out = ui.key(event::KeyEvent::new(
        KeyCode::Char('Q'),
        KeyModifiers::SHIFT,
    ));
    assert!(matches!(out, Input::Idle));
    assert!(ui.prompt.is_none());

    // ':' opens command palette.
    let _ = ui.key(event::KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE));
    assert!(ui.palette.is_some());
    // Esc closes command palette.
    let _ = ui.key(event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(ui.palette.is_none());

    // Ctrl-K opens command palette.
    let _ = ui.key(event::KeyEvent::new(
        KeyCode::Char('k'),
        KeyModifiers::CONTROL,
    ));
    assert!(ui.palette.is_some());
}
