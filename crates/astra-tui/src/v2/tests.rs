//! Integration and unit tests for the clean-sheet Astra TUI v2 shell, modals, and workspaces.
use super::action::{
    BackendEvent, DocKind, ExitProbeResult, KeyOutcome, LoadedDoc, LogSessionEntry, UiCommand,
    WorkspaceTab,
};
use super::i18n::{tr, Lang};
use super::modals::ModalState;
use super::shell;
use super::state::AppState;
use super::theme::{
    format_bytes, format_duration, format_rate, truncate_display, Theme, ThemeMode,
};
use crate::client::core_link::{FakeIpLookupReply, FakeIpMapping};
use crate::client::protocol::{Instance, InstanceDetails, Row};
use astra_ipc::management::v2::{
    NetworkReport, NetworkResult, NetworkState, NodeSourceInfo, NodeSourceKind,
};
use astra_model::{
    control::RouteExplanation,
    logging::LogLevel,
    network_state::{Address, Interface, InterfaceKind, Snapshot as NetStateSnapshot},
    runtime::{
        ChainHop, ChainPath, ChainTelemetry, Connection, DnsQuery, DnsQueryLog, DnsResolverStatus,
        DnsServer, EgressStatus, Group, Member, Mode, RuntimeTelemetry, RuntimeView, Snapshot,
    },
    CoreKind, Inbound, Network, RouteAction, RouteRequest, Target,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{backend::TestBackend, Terminal};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
};
use tokio::sync::mpsc;

fn test_app() -> (AppState, mpsc::UnboundedReceiver<UiCommand>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let context = crate::windows::Context {
        executable: PathBuf::from("astra-tui"),
        home: PathBuf::from("state"),
        config: PathBuf::from("config"),
        bin: PathBuf::from("bin"),
        language: crate::i18n::Language::Simplified,
    };
    let app = AppState::new(
        PathBuf::from("management.sock"),
        context,
        crate::windows::Launch::default(),
        tx,
    );
    (app, rx)
}

fn populated_app() -> (AppState, mpsc::UnboundedReceiver<UiCommand>) {
    let (mut app, rx) = test_app();
    app.apply_backend_event(BackendEvent::InstancesUpdated {
        rows: vec![
            Row {
                instance: Instance {
                    name: "core".into(),
                    kind: CoreKind::Core,
                    config: PathBuf::from("core.toml"),
                },
                pid: Some(4242),
                state: "Running".into(),
                uptime: 3665,
                changed: false,
            },
            Row {
                instance: Instance {
                    name: "edge".into(),
                    kind: CoreKind::Server,
                    config: PathBuf::from("edge.server.toml"),
                },
                pid: None,
                state: "Stopped".into(),
                uptime: 0,
                changed: false,
            },
        ],
        details: HashMap::from([
            (
                "core".into(),
                InstanceDetails {
                    auto_start: true,
                    runtime_supported: true,
                    diagnostics_supported: true,
                    explanation_supported: true,
                    node_tags_supported: true,
                    subscription_nodes_supported: true,
                    listeners: vec!["127.0.0.1:1080".into()],
                    outbounds: vec!["hk-01".into(), "jp-01".into()],
                    outbound_count: 2,
                    rules: 2,
                    log_level: LogLevel::Info,
                    ..Default::default()
                },
            ),
            ("edge".into(), InstanceDetails::default()),
        ]),
    });

    let mut view = RuntimeView::default();
    view.snapshot = Snapshot {
        pid: 4242,
        mode: Mode::Rule,
        system_proxy: true,
        tun: false,
        allow_lan: false,
        upload: 256 * 1024,
        download: 4 * 1024 * 1024,
        proxy_upload: 128 * 1024,
        proxy_download: 3 * 1024 * 1024,
        active: 2,
        total: 19,
        truncated: false,
        connections: vec![
            Connection {
                id: 101,
                source: Some("curl.exe".into()),
                host: "example.com".into(),
                port: 443,
                network: "tcp".into(),
                inbound: "socks5".into(),
                outbound: "PROXY".into(),
                upload: 2048,
                download: 65536,
                elapsed_ms: 4200,
            },
            Connection {
                id: 102,
                source: None,
                host: "198.18.0.5".into(),
                port: 443,
                network: "udp".into(),
                inbound: "tun".into(),
                outbound: "DIRECT".into(),
                upload: 512,
                download: 1024,
                elapsed_ms: 900,
            },
        ],
        groups: vec![Group {
            name: "PROXY".into(),
            mode: "select".into(),
            selected: Some("hk-01".into()),
            testing: false,
            members: vec![
                Member {
                    name: "hk-01".into(),
                    delay_ms: Some(42),
                    alive: Some(true),
                },
                Member {
                    name: "jp-01".into(),
                    delay_ms: Some(185),
                    alive: Some(true),
                },
                Member {
                    name: "sg-01".into(),
                    delay_ms: None,
                    alive: Some(false),
                },
            ],
        }],
    };
    view.telemetry = Some(RuntimeTelemetry {
        egress: Some(Box::new(EgressStatus {
            mode: "auto".into(),
            configured_interface: None,
            interface: Some("eth0".into()),
            friendly_name: Some("Ethernet".into()),
            gateway: Some("192.168.1.1".into()),
            gateway6: None,
        })),
        dns_resolver: Some(Box::new(DnsResolverStatus {
            enabled: true,
            fake_ip: true,
            ipv6: false,
            respect_rules: true,
            listen: vec!["127.0.0.1:1053".parse().unwrap()],
            proxy_nameserver: vec![DnsServer {
                address: "https://1.1.1.1/dns-query".into(),
                transport: "DoH".into(),
            }],
            fallback: vec![],
            direct_nameserver: vec![DnsServer {
                address: "223.5.5.5:53".into(),
                transport: "UDP".into(),
            }],
            policy_count: 1,
        })),
        dns: Some(Box::new(DnsQueryLog {
            records: vec![DnsQuery {
                resolver: "r1".into(),
                id: 1,
                timestamp_ms: 1000,
                domain: "example.com".into(),
                query_type: "A".into(),
                source: "tun".into(),
                upstream: Some("DoH".into()),
                status: "ok".into(),
                answers: vec!["93.184.216.34".into()],
                answers_truncated: false,
                duration_us: 12000,
                error: None,
            }],
            truncated: false,
        })),
        chains: Some(Box::new(ChainTelemetry {
            connections: BTreeMap::from([(
                101,
                ChainPath {
                    hops: vec![ChainHop {
                        name: "hk-01".into(),
                        protocol: "vless".into(),
                    }],
                    groups: vec!["PROXY".into()],
                    status: "active".into(),
                    issue: None,
                },
            )]),
            previews: BTreeMap::new(),
        })),
        ..Default::default()
    });
    app.apply_backend_event(BackendEvent::RuntimeUpdated {
        instance: "core".into(),
        view: Box::new(view),
    });
    app.up_history.extend([1024, 4096, 8192]);
    app.down_history.extend([16384, 65536, 131072]);
    app.last_exit_probe = Some(ExitProbeResult {
        instance: "core".into(),
        outbound: "hk-01".into(),
        connect_ms: Some(44),
        elapsed_ms: 110,
        ip: Some("203.0.113.9".into()),
        error: None,
    });
    app.last_fake_ip = Some(FakeIpLookupReply {
        schema_version: 1,
        instance: "core".into(),
        sampled_at_ms: "1000".into(),
        status: "ok",
        message: None,
        boot_id: Some("b1".into()),
        mappings: vec![FakeIpMapping {
            address: "198.18.0.5".into(),
            domain: Some("example.com".into()),
        }],
    });
    app.last_route_explanation = Some(RouteExplanation {
        api_version: 1,
        pid: 4242,
        revision: 1,
        config: PathBuf::from("core.routing.toml"),
        request: RouteRequest {
            destination_ip: None,
            target: Target {
                host: "example.com".into(),
                port: 443,
            },
            network: Network::Tcp,
            inbound: Inbound::Socks5,
            process: None,
        },
        action: RouteAction::Proxy("PROXY".into()),
        path: "rules[0]".into(),
        default_action: "proxy:PROXY".into(),
        condition: Some(("domain_suffix".into(), "example.com".into())),
    });
    app.network_state = Some(NetStateSnapshot {
        schema_version: 1,
        agent_id: "local".into(),
        sampled_at_ms: "1000".into(),
        dns_sampled_at_ms: "1000".into(),
        interfaces: vec![Interface {
            id: "if1".into(),
            name: "eth0".into(),
            index: 1,
            kind: InterfaceKind::Physical,
            connected: true,
            addresses: vec![Address {
                address: "192.168.1.10".into(),
                prefix_len: Some(24),
            }],
            source: "os".into(),
        }],
        dns: vec![],
        routes: vec![],
        issues: vec![],
        truncated: false,
    });
    app.routing_doc = Some(LoadedDoc {
        instance: "core".into(),
        kind: DocKind::Routing,
        path: PathBuf::from("core.routing.toml"),
        text: "default_action = \"proxy:PROXY\"\ndirect_local = true\n\n[[rules]]\nkind = \"domain_suffix\"\nvalue = \"cn\"\naction = \"direct\"\n".into(),
        original: "default_action = \"proxy:PROXY\"\ndirect_local = true\n\n[[rules]]\nkind = \"domain_suffix\"\nvalue = \"cn\"\naction = \"direct\"\n".into(),
        revision: "r1".into(),
        writable: true,
    });
    app.routing_doc_seq = 1;
    app.loaded_doc = Some(LoadedDoc {
        instance: "core".into(),
        kind: DocKind::Core,
        path: PathBuf::from("core.toml"),
        text: "socks5_listen = \"127.0.0.1:1080\"\n".into(),
        original: "socks5_listen = \"127.0.0.1:1080\"\n".into(),
        revision: "c1".into(),
        writable: true,
    });
    app.loaded_doc_seq = 1;
    app.node_sources = vec![NodeSourceInfo {
        path: PathBuf::from("core.nodes.toml"),
        relative_or_name: "core.nodes.toml".into(),
        kind: NodeSourceKind::Companion,
        exists: true,
        writable: true,
        outbound_count: 2,
    }];
    app.node_tags = vec!["hk-01".into(), "jp-01".into()];
    app.diag_report = Some(NetworkReport {
        operation_id: "op1".into(),
        schema_version: 1,
        revision: "1".into(),
        state: NetworkState::Complete,
        message: "ok".into(),
        started_ms: "100".into(),
        finished_ms: Some("200".into()),
        truncated: false,
        expired: false,
        items: vec![NetworkResult {
            id: "1".into(),
            sampled_at_ms: "150".into(),
            data: serde_json::json!({"event":"summary","sent":3,"received":3}),
        }],
        cursor: "1".into(),
        has_more: false,
    });
    app.log_source = Some("core".into());
    app.log_sessions = vec![LogSessionEntry {
        id: "20261205T110000.000Z".into(),
        started_ms: "1764903600000".into(),
        size: "1024".into(),
        current: true,
    }];
    app.apply_backend_event(BackendEvent::LogsAppended {
        source: "core".into(),
        lines: vec![
            "[11:00:00] INFO core listening on 127.0.0.1:1080".into(),
            "[11:00:01] WARN dns slow response".into(),
            "[11:00:02] ERROR dial failed".into(),
        ],
        reset: true,
    });
    (app, rx)
}

fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn theme_and_formatting_handle_cjk_widths_safely() {
    let mut theme = Theme::new(ThemeMode::Dark);
    assert!(!theme.is_mono());
    theme.toggle();
    assert!(theme.is_mono());

    assert_eq!(truncate_display("hello", 10), "hello");
    assert_eq!(truncate_display("你好世界测试", 5), "你好…");
    assert_eq!(truncate_display("你好", 1), "…");
    assert_eq!(truncate_display("abc", 0), "");

    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(1536), "1.50 KiB");
    assert_eq!(format_rate(2048), "2.00 KiB/s");
    assert_eq!(format_duration(45), "45s");
    assert_eq!(format_duration(125), "2m 05s");
    assert_eq!(format_duration(3720), "1h 02m");
}

#[test]
fn language_toggle_and_tabs_work() {
    assert_eq!(WorkspaceTab::from_digit('1'), Some(WorkspaceTab::Control));
    assert_eq!(WorkspaceTab::from_digit('5'), Some(WorkspaceTab::Logs));
    assert_eq!(WorkspaceTab::from_digit('9'), None);

    let l = Lang::ZhCn;
    assert_eq!(tr(l, "控制", "Control"), "控制");
    assert_eq!(tr(l.toggle(), "控制", "Control"), "Control");
}

#[test]
fn shell_renders_all_five_workspaces_across_sizes_and_themes_without_panic() {
    let (mut app, _rx) = populated_app();

    for theme_mode in [ThemeMode::Dark, ThemeMode::Mono] {
        app.theme = Theme::new(theme_mode);
        for lang in [Lang::ZhCn, Lang::En] {
            app.lang = lang;
            for tab in WorkspaceTab::ALL {
                app.tab = tab;
                for (w, h) in [(140, 40), (80, 24), (48, 12)] {
                    let backend = TestBackend::new(w, h);
                    let mut terminal = Terminal::new(backend).unwrap();
                    terminal
                        .draw(|frame| super::render_app(&app, frame))
                        .unwrap();
                    let screen = buffer_text(&terminal);
                    assert!(screen.contains("ASTRA"));
                }
            }
        }
    }

    // Tiny guard below 48x12 must never panic and renders warning message.
    for (w, h) in [(47, 11), (10, 4), (0, 0)] {
        let backend = TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| super::render_app(&app, frame))
            .unwrap();
        if w >= 20 && h >= 4 {
            let screen = buffer_text(&terminal);
            assert!(screen.contains("min 48x12"));
        }
    }
}

#[test]
fn text_input_capture_blocks_global_hotkeys() {
    let (mut app, mut rx) = test_app();
    app.switch_tab(WorkspaceTab::Traffic);
    assert!(matches!(rx.try_recv(), Ok(UiCommand::QueryNetworkState)));
    app.traffic.filter_focused = true;

    for ch in ['1', 'm', 's', 't', 'l', 'q', '?', ':'] {
        let outcome =
            shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        assert_eq!(outcome, KeyOutcome::Handled, "char {ch} should be captured");
    }
    assert_eq!(app.tab, WorkspaceTab::Traffic);
    assert!(!app.should_quit);
    assert!(app.modal.is_none());
    assert_eq!(app.traffic.conn_filter.text, "1mstlq?:");
    assert!(rx.try_recv().is_err());

    // Also verify text input isolation on Control, Routing, Profiles, and Logs.
    app.traffic.filter_focused = false;
    app.tab = WorkspaceTab::Control;
    app.control.filter_active = true;
    assert_eq!(
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        KeyOutcome::Handled
    );
    assert!(!app.should_quit);
    app.control.filter_active = false;

    app.tab = WorkspaceTab::Routing;
    app.routing.filter_focused = true;
    assert_eq!(
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE)),
        KeyOutcome::Handled
    );
    assert_eq!(app.tab, WorkspaceTab::Routing);
    app.routing.filter_focused = false;

    app.tab = WorkspaceTab::Profiles;
    app.profiles.filter_focused = true;
    assert_eq!(
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE)),
        KeyOutcome::Handled
    );
    assert!(app.modal.is_none());
    app.profiles.filter_focused = false;

    app.tab = WorkspaceTab::Logs;
    app.logs.search_focused = true;
    assert_eq!(
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE)),
        KeyOutcome::Handled
    );
    assert!(app.modal.is_none());
    app.logs.search_focused = false;

    let outcome = shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
    assert_eq!(outcome, KeyOutcome::Handled);
    assert_eq!(app.tab, WorkspaceTab::Routing);

    let outcome = shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    assert_eq!(outcome, KeyOutcome::Quit);
}

#[test]
fn header_tab_switching_mode_toggles_and_mouse_clicks_work_e2e() {
    let (mut app, mut rx) = populated_app();
    let area = ratatui::layout::Rect::new(0, 0, 120, 36);

    // Keyboard tab switching 1..5.
    for (digit, expected) in [
        ('2', WorkspaceTab::Traffic),
        ('3', WorkspaceTab::Routing),
        ('4', WorkspaceTab::Profiles),
        ('5', WorkspaceTab::Logs),
        ('1', WorkspaceTab::Control),
    ] {
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char(digit), KeyModifiers::NONE));
        assert_eq!(app.tab, expected);
    }
    while rx.try_recv().is_ok() {}

    // Global mode/SysProxy/TUN/LAN hotkeys emit exact runtime commands.
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
    assert!(matches!(
        rx.try_recv(),
        Ok(UiCommand::SetMode {
            mode: Mode::Global,
            ..
        })
    ));
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
    assert!(matches!(
        rx.try_recv(),
        Ok(UiCommand::SetSystemProxy { enabled: false, .. })
    ));
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
    assert!(matches!(
        rx.try_recv(),
        Ok(UiCommand::SetTun { enabled: true, .. })
    ));
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    assert!(matches!(
        rx.try_recv(),
        Ok(UiCommand::SetAllowLan { enabled: true, .. })
    ));

    // Row 1 click near x=12 hits Tab 2 (Traffic).
    assert!(shell::handle_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 12,
            row: 1,
            modifiers: KeyModifiers::NONE,
        },
        area,
    ));
    assert_eq!(app.tab, WorkspaceTab::Traffic);

    // Right-side utility pills on Row 1: Lang, Theme, Help.
    let lang_before = app.lang;
    assert!(shell::handle_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 105,
            row: 1,
            modifiers: KeyModifiers::NONE,
        },
        area,
    ));
    assert_ne!(app.lang, lang_before);

    // Mouse interaction inside active workspace body (switch Traffic sub-tab or select row).
    let _ = shell::handle_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 10,
            modifiers: KeyModifiers::NONE,
        },
        area,
    );
}

#[test]
fn help_and_command_palette_execute_actions_e2e() {
    let (mut app, mut rx) = populated_app();
    while rx.try_recv().is_ok() {}

    // Help modal open, scroll, and close.
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(matches!(app.modal, Some(ModalState::Help { scroll: 0 })));
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert!(matches!(app.modal, Some(ModalState::Help { scroll: 1 })));
    {
        let backend = TestBackend::new(100, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| super::render_app(&app, frame))
            .unwrap();
        let screen = buffer_text(&terminal);
        assert!(screen.contains("Ctrl+S"));
    }
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.modal.is_none());

    // Palette search -> Toggle Theme to Mono.
    shell::handle_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
    );
    assert!(matches!(app.modal, Some(ModalState::Palette { .. })));
    for ch in "theme".chars() {
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.modal.is_none());
    assert!(app.theme.is_mono());

    // Palette search -> Shutdown -> Confirm dialog -> Confirm.
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE));
    for ch in "shutdown".chars() {
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(app.modal, Some(ModalState::Confirm { .. })));
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert!(app.modal.is_none());
    assert!(matches!(rx.try_recv(), Ok(UiCommand::ShutdownAll)));
}

#[test]
fn runtime_events_compute_rates_safely_and_offline_emits_no_toast() {
    let (mut app, _rx) = test_app();
    app.active_instance = Some("core".into());

    let mut view1 = RuntimeView::default();
    view1.snapshot = Snapshot {
        pid: 100,
        mode: Mode::Rule,
        upload: 1000,
        download: 2000,
        ..Default::default()
    };
    app.apply_backend_event(BackendEvent::RuntimeUpdated {
        instance: "core".into(),
        view: Box::new(view1),
    });
    assert!(app.core_online);

    // Core restart with smaller counters must not underflow.
    let mut view2 = RuntimeView::default();
    view2.snapshot = Snapshot {
        pid: 101,
        mode: Mode::Global,
        upload: 100,
        download: 200,
        ..Default::default()
    };
    app.apply_backend_event(BackendEvent::RuntimeUpdated {
        instance: "core".into(),
        view: Box::new(view2),
    });
    assert_eq!(app.up_bps, 0);
    assert_eq!(app.down_bps, 0);

    app.apply_backend_event(BackendEvent::CoreOffline {
        instance: "core".into(),
        reason: None,
    });
    assert!(!app.core_online);
    assert!(app.toast.is_none());
}

#[test]
fn modals_text_editor_validates_and_saves() {
    let (mut app, mut rx) = test_app();
    app.instances.push(Row {
        instance: Instance {
            name: "core".into(),
            kind: CoreKind::Core,
            config: PathBuf::from("core.toml"),
        },
        pid: None,
        state: "Stopped".into(),
        uptime: 0,
        changed: false,
    });
    app.active_instance = Some("core".into());

    app.open_text_editor(LoadedDoc {
        instance: "core".into(),
        kind: DocKind::Core,
        path: PathBuf::from("core.toml"),
        text: "socks5_listen = \"127.0.0.1:1080\"\n".into(),
        original: "socks5_listen = \"127.0.0.1:1080\"\n".into(),
        revision: "rev1".into(),
        writable: true,
    });

    // Save valid TOML via Ctrl+S.
    let outcome = shell::handle_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
    );
    assert_eq!(outcome, KeyOutcome::Handled);
    assert!(app.modal.is_none());
    assert!(matches!(rx.try_recv(), Ok(UiCommand::SaveConfig { .. })));

    // Open stale session confirm modal and confirm.
    app.apply_backend_event(BackendEvent::StaleSessionPrompt {
        instance: "core".into(),
        message: "old session".into(),
    });
    assert!(matches!(app.modal, Some(ModalState::Confirm { .. })));
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert!(app.modal.is_none());
    assert!(matches!(
        rx.try_recv(),
        Ok(UiCommand::ForceStartInstance { .. })
    ));
}

#[test]
fn launch_view_routes_diagnostics_dns_and_nodes() {
    let make = |view: crate::windows::View| {
        let (tx, rx) = mpsc::unbounded_channel();
        let context = crate::windows::Context {
            executable: PathBuf::from("astra-tui"),
            home: PathBuf::from("state"),
            config: PathBuf::from("config"),
            bin: PathBuf::from("bin"),
            language: crate::i18n::Language::English,
        };
        let mut launch = crate::windows::Launch::default();
        launch.view = Some(view);
        launch.instance = Some("core".into());
        (
            AppState::new(PathBuf::from("management.sock"), context, launch, tx),
            rx,
        )
    };

    let (mut diag_app, mut diag_rx) = make(crate::windows::View::Diagnostics);
    assert_eq!(diag_app.tab, WorkspaceTab::Routing);
    assert_eq!(
        diag_app.routing.sub_view,
        super::ws_routing::SubView::Diagnostics
    );
    // Simulate active Core instance + initial switch_tab triggered at startup.
    diag_app.instances.push(Row {
        instance: Instance {
            name: "core".into(),
            kind: CoreKind::Core,
            config: PathBuf::from("core.toml"),
        },
        pid: Some(1),
        state: "Running".into(),
        uptime: 1,
        changed: false,
    });
    diag_app.switch_tab(WorkspaceTab::Routing);
    let mut cmds = Vec::new();
    while let Ok(cmd) = diag_rx.try_recv() {
        cmds.push(cmd);
    }
    assert!(cmds
        .iter()
        .any(|c| matches!(c, UiCommand::QueryNetworkState)));
    assert!(cmds
        .iter()
        .any(|c| matches!(c, UiCommand::LoadNodeTags { .. })));

    let (dns_app, _) = make(crate::windows::View::Dns);
    assert_eq!(dns_app.tab, WorkspaceTab::Traffic);
    assert_eq!(dns_app.traffic.sub_tab, 1);

    let (nodes_app, _) = make(crate::windows::View::Nodes);
    assert_eq!(nodes_app.tab, WorkspaceTab::Profiles);
    assert_eq!(
        nodes_app.profiles.doc_target,
        super::ws_profiles::DocTarget::Nodes
    );

    let (tui_log_app, _) = make(crate::windows::View::TuiLog);
    assert_eq!(tui_log_app.tab, WorkspaceTab::Logs);
    assert!(tui_log_app.tui_log_enabled);
}

#[test]
fn ctrl_c_quits_even_when_input_or_modal_focused() {
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);

    // Control filter active
    let (mut app, _) = populated_app();
    app.switch_tab(WorkspaceTab::Control);
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    assert!(app.control.filter_active);
    assert_eq!(shell::handle_key(&mut app, ctrl_c), KeyOutcome::Quit);
    assert!(app.should_quit);

    // Traffic filter active
    let (mut app, _) = populated_app();
    app.switch_tab(WorkspaceTab::Traffic);
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    assert!(app.traffic.filter_focused);
    assert_eq!(shell::handle_key(&mut app, ctrl_c), KeyOutcome::Quit);
    assert!(app.should_quit);

    // Routing filter active
    let (mut app, _) = populated_app();
    app.switch_tab(WorkspaceTab::Routing);
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    assert!(app.routing.filter_focused);
    assert_eq!(shell::handle_key(&mut app, ctrl_c), KeyOutcome::Quit);
    assert!(app.should_quit);

    // Profiles filter active
    let (mut app, _) = populated_app();
    app.switch_tab(WorkspaceTab::Profiles);
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    assert!(app.profiles.filter_focused);
    assert_eq!(shell::handle_key(&mut app, ctrl_c), KeyOutcome::Quit);
    assert!(app.should_quit);

    // Logs filter active
    let (mut app, _) = populated_app();
    app.switch_tab(WorkspaceTab::Logs);
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    assert!(app.logs.search_focused);
    assert_eq!(shell::handle_key(&mut app, ctrl_c), KeyOutcome::Quit);
    assert!(app.should_quit);

    // Open InputPrompt modal
    let (mut app, _) = populated_app();
    app.open_input_prompt(
        "Test",
        "Hint",
        "",
        super::modals::PromptTarget::CreateInstance {
            kind: CoreKind::Core,
        },
    );
    assert!(app.modal.is_some());
    assert_eq!(shell::handle_key(&mut app, ctrl_c), KeyOutcome::Quit);
    assert!(app.should_quit);
}

#[test]
fn command_palette_mouse_scroll_clamps_and_click_uses_scroll_offset() {
    let (mut app, _) = populated_app();
    let area = ratatui::layout::Rect::new(0, 0, 80, 14);
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE));
    assert!(matches!(app.modal, Some(ModalState::Palette { .. })));

    // Scroll down past the end of the list repeatedly; selection must clamp.
    for _ in 0..200 {
        assert!(shell::handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 30,
                row: 7,
                modifiers: KeyModifiers::NONE,
            },
            area,
        ));
    }
    let selected_at_bottom = match &app.modal {
        Some(ModalState::Palette { selected, .. }) => *selected,
        _ => panic!("expected palette modal"),
    };
    assert!(selected_at_bottom < 100);

    // One ScrollUp must step directly from the clamped last item.
    shell::handle_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 30,
            row: 7,
            modifiers: KeyModifiers::NONE,
        },
        area,
    );
    let selected_after_up = match &app.modal {
        Some(ModalState::Palette { selected, .. }) => *selected,
        _ => panic!("expected palette modal"),
    };
    assert_eq!(selected_after_up + 1, selected_at_bottom);

    // Scroll back down to the very bottom item (ShutdownAll) and click the bottom list row.
    shell::handle_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 30,
            row: 7,
            modifiers: KeyModifiers::NONE,
        },
        area,
    );
    let popup = super::modals::centered_rect(area, 70, 70, 44, 10);
    let last_list_row = popup.y + popup.height - 2;
    assert!(shell::handle_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: popup.x + 4,
            row: last_list_row,
            modifiers: KeyModifiers::NONE,
        },
        area,
    ));
    // Bottom entry is ShutdownAll, which opens a danger Confirm modal.
    assert!(matches!(
        app.modal,
        Some(ModalState::Confirm { danger: true, .. })
    ));
}
