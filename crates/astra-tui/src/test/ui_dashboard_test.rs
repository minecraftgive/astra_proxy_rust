use super::super::shell::{OVERVIEW, PROFILES};
use super::*;
use astra_model::runtime::Mode;
use ratatui::backend::TestBackend;

#[test]
fn escape_closes_dialog_without_leaving_current_page() {
    let mut ui = Ui::new(Kind::Core);
    ui.navigate(PROFILES);
    ui.navigate(PROXIES);
    ui.help_scroll = Some(0);
    let escape = event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    ui.key(escape);
    assert!(ui.help_scroll.is_none());
    assert_eq!(ui.page, PROXIES);
    ui.key(escape);
    assert_eq!(ui.page, PROXIES);
}

fn sample() -> Ui {
    let mut ui = Ui::new(Kind::Core);
    ui.rows = (0..24)
        .map(|index| Row {
            instance: Instance {
                name: format!("proxy-{index:02}"),
                kind: Kind::Core,
                config: format!("/profiles/proxy-{index:02}.toml").into(),
            },
            pid: Some(100 + index),
            state: "Running".into(),
            uptime: 3723,
            changed: false,
        })
        .collect();
    ui.details.insert(
        "proxy-00".into(),
        InstanceDetails {
            modes: vec!["Rules".into(), "System proxy".into()],
            listeners: vec!["SOCKS5 127.0.0.1:7890".into()],
            outbounds: vec!["Tokyo [select]".into(), "Singapore [url-test]".into()],
            outbound_count: 12,
            rules: 114,
            diagnostics_supported: true,
            ..InstanceDetails::default()
        },
    );
    ui
}
fn click(rect: Rect) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: rect.x,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    }
}
fn render(ui: &Ui, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| ui.render(f)).unwrap();
    terminal
}
fn screen(terminal: &Terminal<TestBackend>) -> String {
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}
fn live_sample() -> Ui {
    use astra_model::runtime::Connection;
    use astra_model::runtime::Group;
    use astra_model::runtime::Member;
    use astra_model::runtime::Snapshot;
    let mut ui = sample();
    ui.accept_runtime(
        "proxy-00".into(),
        Snapshot {
            pid: 100,
            mode: Mode::Rule,
            system_proxy: true,
            active: 3,
            total: 9,
            upload: 50_000,
            download: 900_000,
            // Deliberately unsorted: the Overview orders by total traffic.
            connections: vec![
                Connection {
                    id: 3,
                    source: None,
                    host: "data.bilibili.com".into(),
                    port: 443,
                    network: "Udp".into(),
                    inbound: "Tun".into(),
                    outbound: "DIRECT".into(),
                    upload: 353_500,
                    download: 87_600,
                    elapsed_ms: 3000,
                },
                Connection {
                    id: 2,
                    source: None,
                    host: "claude.ai".into(),
                    port: 443,
                    network: "Tcp".into(),
                    inbound: "Mixed".into(),
                    outbound: "AJP-80-Direct-Vision".into(),
                    upload: 1_400_000,
                    download: 44_900,
                    elapsed_ms: 3000,
                },
                Connection {
                    id: 1,
                    source: None,
                    host: "j-cn-live-comet.chat.bilibili.com".into(),
                    port: 2245,
                    network: "Tcp".into(),
                    inbound: "Mixed".into(),
                    outbound: "DIRECT".into(),
                    upload: 18_800,
                    download: 19_800_000,
                    elapsed_ms: 3000,
                },
            ],
            groups: vec![
                Group {
                    name: "PROXY".into(),
                    mode: "select".into(),
                    selected: Some("AJP-80-Direct-Vision".into()),
                    testing: false,
                    members: vec![Member {
                        name: "AJP-80-Direct-Vision".into(),
                        delay_ms: Some(38),
                        alive: Some(true),
                    }],
                },
                Group {
                    name: "DIRECT".into(),
                    mode: "select".into(),
                    selected: Some("DIRECT".into()),
                    testing: false,
                    members: vec![],
                },
            ],
            ..Snapshot::default()
        },
    );
    ui.accept_runtime("proxy-00".into(), ui.live().unwrap().clone());
    ui.runtime.rates = [2_300, 762_900];
    for value in 0..64u64 {
        ui.runtime.history[0].push_back(if value % 3 == 0 { 2_300 } else { 0 });
        ui.runtime.history[1].push_back(762_900 - value * 8_000);
    }
    ui
}
#[test]
fn retained_pid_does_not_make_an_unresponsive_core_look_healthy() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = sample();
        ui.rows[0].state = "Unresponsive".into();
        assert_eq!(
            indicator_state(&ui.rows[0]),
            ("●", Color::Red, Some("Unresponsive"))
        );
        ui.rows[0].state = "Starting".into();
        assert_eq!(
            indicator_state(&ui.rows[0]),
            ("●", Color::Yellow, Some("Starting"))
        );
    });
}
#[test]
fn network_recovery_notice_keeps_conflict_evidence_visible() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = sample();
        ui.details.get_mut("proxy-00").unwrap().network_recovery =
            Some(astra_model::recovery::Notice {
                state: astra_model::recovery::RecoveryState::Conflict,
                timestamp_ms: 1700000000000,
                message: "Route changed externally; retained".into(),
                journal: "C:/Astra/recovery.json".into(),
                boot_id: "boot".into(),
            });
        let notices = ui.notices();
        assert_eq!(notices.len(), 3);
        assert!(notices.iter().all(|(color, _)| *color == Color::Red));
        assert!(
            notices[0].1.contains("Network recovery conflict") && notices[0].1.contains("2023-")
        );
        assert!(notices[1].1.contains("retained"));
        assert!(notices[2].1.contains("C:/Astra/recovery.json"));
        assert!(ui.next_notice_expiry().is_none());
        let old = Instant::now().checked_sub(Duration::from_secs(16)).unwrap();
        for (_, message) in &notices {
            ui.overlays
                .notice_since
                .borrow_mut()
                .insert(message.clone(), old);
        }
        assert_eq!(ui.notices(), notices, "conflicts never time out");
        ui.details
            .get_mut("proxy-00")
            .unwrap()
            .network_recovery
            .as_mut()
            .unwrap()
            .state = astra_model::recovery::RecoveryState::Pending;
        let pending = ui.notices();
        assert_eq!(pending.len(), 3);
        assert!(pending.iter().all(|(color, _)| *color == Color::Red));
        assert!(ui.next_notice_expiry().is_none());
    });
}
#[test]
fn network_recovery_success_expires_without_reviving_on_redraw() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = sample();
        ui.details.get_mut("proxy-00").unwrap().network_recovery =
            Some(astra_model::recovery::Notice {
                state: astra_model::recovery::RecoveryState::Recovered,
                timestamp_ms: 1700000000000,
                message: "Owned network settings restored".into(),
                journal: "C:/Astra/recovery.json".into(),
                boot_id: "boot".into(),
            });
        let text = screen(&render(&ui, 140, 40));
        assert!(text.contains("Attention"));
        assert!(text.contains("Network settings recovered"));
        assert!(text.contains("Owned network settings restored"));
        assert!(text.contains("C:/Astra/recovery.json"));
        assert_eq!(ui.notices().len(), 3);
        assert!(ui.next_notice_expiry().is_some());
        assert!(!ui.expire_notices(), "not due yet");

        let old = Instant::now().checked_sub(Duration::from_secs(16)).unwrap();
        for shown in ui.overlays.notice_since.borrow_mut().values_mut() {
            *shown = old;
        }
        ui.overlays
            .notice_expiry
            .set(Some(old + Duration::from_secs(15)));
        assert!(ui.expire_notices(), "wake even without input or telemetry");
        assert!(ui.next_notice_expiry().is_none());
        assert!(!ui.expire_notices(), "consume the idle wakeup only once");
        for _ in 0..2 {
            let text = screen(&render(&ui, 140, 40));
            assert!(!text.contains("Attention"));
            assert!(!text.contains("Network settings recovered"));
            assert!(!text.contains("Owned network settings restored"));
            assert!(!text.contains("C:/Astra/recovery.json"));
            assert!(ui.next_notice_expiry().is_none());
        }
        assert!(ui.details["proxy-00"].network_recovery.is_some());
    });
}
#[test]
fn overview_notice_expiry_waits_until_overview_is_visible() {
    let mut ui = sample();
    ui.rows[0].changed = true;
    assert_eq!(ui.notices().len(), 1);
    let deadline = ui.next_notice_expiry().unwrap();
    ui.page = PROFILES;
    assert!(ui.next_notice_expiry().is_none());
    assert!(!ui.expire_notices());
    ui.page = OVERVIEW;
    assert_eq!(ui.next_notice_expiry(), Some(deadline));
    ui.rows[0].changed = false;
    assert!(ui.notices().is_empty());
    assert!(ui.next_notice_expiry().is_none());
}
#[test]
fn overview_attention_hides_warnings_but_keeps_errors() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = sample();
        ui.rows[0].state = "Exited(1)".into();
        ui.rows[0].pid = None;
        ui.rows[0].changed = true;
        assert_eq!(ui.notices().len(), 2, "error and warning both shown");
        let old = Instant::now().checked_sub(Duration::from_secs(16)).unwrap();
        for shown in ui.overlays.notice_since.borrow_mut().values_mut() {
            *shown = old;
        }
        let notices = ui.notices();
        assert_eq!(notices.len(), 1, "warning timed out");
        assert_eq!(notices[0].0, Color::Red, "error persists");
        assert!(notices[0].1.contains("Core stopped unexpectedly"));
        assert!(ui.next_notice_expiry().is_none());
    });
}
#[test]
fn overview_layout_prioritizes_connections_and_adapts_to_width() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let ui = live_sample();
        let text = screen(&render(&ui, 140, 40));
        assert_eq!(text.matches("Astra").count(), 1);
        assert!(text.contains(" 1 Overview "));
        assert!(text.contains("Live connections · 3/3"));
        assert!(text.contains("Snapshot"));
        assert!(text.contains("● proxy-00 · Rules + System proxy"));
        assert!(text.contains("Controls"));
        assert!(text.contains("S System proxy ●"));
        assert!(text.contains("N Network tools"));
        assert!(
            "▁▂▃▄▅▆▇█".chars().any(|glyph| text.contains(glyph)),
            "embedded traffic chart missing"
        );
        let order = ["j-cn-live-comet", "claude.ai", "data.bilibili.com"]
            .map(|host| text.find(host).unwrap());
        assert!(
            order.windows(2).all(|pair| pair[0] < pair[1]),
            "connections are not sorted by traffic: {order:?}"
        );

        let text = screen(&render(&ui, 100, 30));
        assert!(text.contains("Proxy groups · 2"));
        assert!(!text.contains("Snapshot"));
        assert!(text.contains("m Rule"));
        assert!(text.contains("S System proxy ●"));

        let text = screen(&render(&ui, 70, 30));
        // Too narrow for rates: the header keeps the profile, mode and exit node.
        assert!(text.contains("Astra │ ● proxy-00 Connected │ Rule Exit AJP-80-Direct-Vision (—)"));
        assert!(!text.contains("/s"));
        assert!(text.contains(" 1 Overview "));
        assert!(text.contains("DIRECT · Tcp"));
        assert!(text.contains("S proxy ●"));
        assert!(text.contains("A LAN ○"));
        assert!(!text.contains("Snapshot"));
    });
}
#[test]
fn header_rates_keep_columns_and_actions_stay_in_controls() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        for width in [120, 140, 190] {
            let mut ui = live_sample();
            let mut columns = None;
            for value in [0, 1_023, 1_048_575, 1 << 30, u64::MAX] {
                ui.runtime.rates = [value, value / 2];
                ui.runtime.direct_rates = [value / 3, value / 4];
                let terminal = render(&ui, width, 30);
                let buffer = terminal.backend().buffer();
                let up: Vec<_> = (0..width)
                    .filter(|&x| buffer[(x, 0)].symbol() == "↑")
                    .collect();
                let down: Vec<_> = (0..width)
                    .filter(|&x| buffer[(x, 1)].symbol() == "↓")
                    .collect();
                assert_eq!(up.len(), 2, "both rate columns at width {width}");
                assert_eq!(up, down, "upload and download columns align");
                assert_eq!(columns.get_or_insert(up.clone()), &up);
                let footer: String = (0..width).map(|x| buffer[(x, 28)].symbol()).collect();
                assert!(footer.contains("F2") && footer.contains("F1"));

                let controls_y = (0..30)
                    .find(|&y| {
                        (0..width)
                            .map(|x| buffer[(x, y)].symbol())
                            .collect::<String>()
                            .contains("Controls")
                    })
                    .unwrap();
                let hits = ui.hits.borrow();
                let tools = hits
                    .iter()
                    .find(|(_, target)| matches!(target, Target::NetTools))
                    .unwrap()
                    .0;
                // The header's profile segment also connects; this is the Controls button.
                let connect = hits
                    .iter()
                    .find(|(rect, target)| matches!(target, Target::Connect) && rect.y > 2)
                    .unwrap()
                    .0;
                assert!(tools.y > controls_y);
                assert!(tools.y < controls_y + ui.runtime_controls_height(width) - 1);
                assert_eq!(tools.y, connect.y);
                assert!(tools.right() < connect.x);
                assert!(connect.right() >= width - 3 && connect.right() < width);
            }
            // Missing telemetry still reserves both aligned rate columns.
            let terminal = render(&sample(), width, 30);
            let buffer = terminal.backend().buffer();
            let up: Vec<_> = (0..width)
                .filter(|&x| buffer[(x, 0)].symbol() == "↑")
                .collect();
            let down: Vec<_> = (0..width)
                .filter(|&x| buffer[(x, 1)].symbol() == "↓")
                .collect();
            assert_eq!(up.len(), 2);
            assert_eq!(up, down);
            if width >= 190 {
                assert_eq!(columns.unwrap(), up, "same format, same columns");
            }
        }
    });
}

#[test]
fn snapshot_second_row_shows_session_totals_and_cycles_node_windows() {
    use astra_model::runtime::{Coverage, NodeTraffic, RuntimeTelemetry};
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = live_sample();
        let snapshot = ui.runtime.snapshot.as_mut().unwrap();
        snapshot.proxy_upload = 2048;
        snapshot.proxy_download = 3072;
        snapshot.upload = 6144;
        snapshot.download = 8192;
        ui.runtime.telemetry = Some(RuntimeTelemetry {
            coverage: Coverage::Complete,
            traffic: Some(Box::new(astra_model::runtime::TrafficTelemetry {
                nodes: Some(
                    [(
                        "AJP-80-Direct-Vision".into(),
                        NodeTraffic {
                            session: 1024,
                            hour: 2048,
                            day: 3072,
                            week: 4096,
                            month: 5120,
                            persist: 6144,
                        },
                    )]
                    .into(),
                ),
                history_error: None,
                selected_node: None,
            })),
            ..Default::default()
        });
        for (label, value) in [
            ("this session", "1.0K"),
            ("1h", "2.0K"),
            ("24h", "3.0K"),
            ("7d", "4.0K"),
            ("1mon", "5.0K"),
            ("persist", "6.0K"),
            ("this session", "1.0K"),
        ] {
            for width in [120, 140, 190] {
                let terminal = render(&ui, width, 30);
                let buffer = terminal.backend().buffer();
                let title_y = (0..30)
                    .find(|&y| {
                        (0..width)
                            .map(|x| buffer[(x, y)].symbol())
                            .collect::<String>()
                            .contains("Snapshot")
                    })
                    .unwrap();
                let line: String = (0..width)
                    .map(|x| buffer[(x, title_y + 2)].symbol())
                    .collect();
                assert!(
                    line.contains(&format!("Proxy 5.0K · Direct 9.0K │ {label} {value}")),
                    "{width}: {line}"
                );
            }
            ui.focus.region = focus::Region::Secondary;
            ui.key(event::KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        }
        ui.runtime.snapshot.as_mut().unwrap().groups[0].selected = Some("unknown".into());
        assert_eq!(
            ui.node_traffic(),
            None,
            "never attribute profile totals to another node"
        );
        ui.runtime.telemetry = None;
        assert_eq!(
            ui.node_traffic(),
            None,
            "old cores have no per-node history"
        );
        assert_eq!(ui.session_traffic(), Some((5120, 9216)));
    });
}

#[test]
fn traffic_period_shortcut_does_not_capture_text_input_or_modified_keys() {
    let mut ui = live_sample();
    for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
        ui.key(event::KeyEvent::new(KeyCode::Char('b'), modifiers));
        assert_eq!(
            ui.live_state.traffic_period,
            crate::client::traffic::Period::Session
        );
    }
    ui.live_state.connection_filtering = true;
    ui.key(event::KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    assert_eq!(ui.live_state.connection_filter, "b");
    assert_eq!(
        ui.live_state.traffic_period,
        crate::client::traffic::Period::Session
    );
}

#[test]
fn cumulative_traffic_fits_in_all_languages_and_keeps_missing_data_distinct_from_zero() {
    use astra_model::runtime::{Coverage, NodeTraffic, RuntimeTelemetry};
    for language in [
        crate::i18n::Language::English,
        crate::i18n::Language::Simplified,
        crate::i18n::Language::Traditional,
    ] {
        crate::i18n::with_language(language, || {
            let mut ui = live_sample();
            let snapshot = ui.runtime.snapshot.as_mut().unwrap();
            snapshot.upload = u64::MAX;
            snapshot.download = u64::MAX;
            snapshot.proxy_upload = u64::MAX / 2;
            snapshot.proxy_download = u64::MAX / 2;
            ui.runtime.telemetry = Some(RuntimeTelemetry {
                coverage: Coverage::Complete,
                traffic: Some(Box::new(astra_model::runtime::TrafficTelemetry {
                    nodes: Some(
                        [(
                            "AJP-80-Direct-Vision".into(),
                            NodeTraffic {
                                session: u64::MAX,
                                ..Default::default()
                            },
                        )]
                        .into(),
                    ),
                    history_error: None,
                    selected_node: None,
                })),
                ..Default::default()
            });
            assert!(screen(&render(&ui, 120, 30)).contains("this session 16.0E"));
            ui.runtime_disconnected("offline".into());
            let text = screen(&render(&ui, 120, 30));
            assert!(text.contains("16.0E ~"), "{language:?}: {text}");
            ui.reset_runtime_identity();
            assert!(screen(&render(&ui, 120, 30)).contains("this session —"));
        });
    }
}

#[test]
fn overview_expands_traffic_and_stays_stable_in_small_windows() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = live_sample();
        ui.key(event::KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        let text = screen(&render(&ui, 140, 40));
        assert!(text.contains("Proxy traffic"));
        assert!(text.contains("z collapse"));
        ui.key(event::KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        assert!(!screen(&render(&ui, 140, 40)).contains("Traffic"));
        for (width, height) in [(1, 1), (8, 4), (20, 6), (60, 20), (90, 24)] {
            let _ = render(&ui, width, height);
        }
    });
}
#[test]
fn narrow_overview_scrolls_from_connections_into_proxy_groups() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        use astra_model::runtime::Group;
        use astra_model::runtime::Member;
        let mut ui = live_sample();
        let mut snapshot = ui.live().unwrap().clone();
        for index in 0..10 {
            snapshot.groups.push(Group {
                name: format!("GROUP-{index}"),
                mode: "select".into(),
                selected: Some(format!("node-{index}")),
                testing: false,
                members: vec![Member {
                    name: format!("node-{index}"),
                    delay_ms: Some(20 + index),
                    alive: Some(true),
                }],
            });
        }
        ui.accept_runtime("proxy-00".into(), snapshot);
        let _ = render(&ui, 70, 30);
        let limit = ui.overview_item_count.get();
        assert_eq!(limit, 15);
        for _ in 0..limit {
            ui.key(event::KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        let text = screen(&render(&ui, 70, 30));
        assert!(
            text.contains("GROUP-9"),
            "proxy groups did not scroll: {text}"
        );
    });
}
#[test]
fn overview_folds_shared_targets_and_renders_aggregate_traffic() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        for width in [140, 70] {
            let mut ui = live_sample();
            let mut snapshot = ui.live().unwrap().clone();
            let mut first = snapshot.connections[0].clone();
            first.id = 10;
            first.host = "chatgpt.com".into();
            first.port = 443;
            first.upload = 1024;
            first.download = 2048;
            let mut second = first.clone();
            second.id = 11;
            second.upload = 2048;
            second.download = 4096;
            snapshot.connections = vec![first, second];
            snapshot.active = 2;
            ui.accept_runtime("proxy-00".into(), snapshot);
            let text = screen(&render(&ui, width, 30));
            assert!(text.contains("▸ chatgpt.com:443 (2)"), "{text}");
            assert!(text.contains("3.0 KiB") && text.contains("6.0 KiB"));
            assert!(!ui
                .hits
                .borrow()
                .iter()
                .any(|(_, target)| matches!(target, Target::Connection(_))));
            let header = ui
                .hits
                .borrow()
                .iter()
                .find_map(|(area, target)| {
                    matches!(target, Target::ConnectionRow(_)).then_some(*area)
                })
                .unwrap();
            ui.mouse(click(header));
            assert_eq!(ui.page, OVERVIEW);
            let text = screen(&render(&ui, width, 30));
            assert!(text.contains("▾ chatgpt.com:443 (2)"), "{text}");
            for id in [10, 11] {
                assert!(ui.hits.borrow().iter().any(
                    |(_, target)| matches!(target, Target::Connection(value) if *value == id)
                ));
            }
            let header = ui
                .hits
                .borrow()
                .iter()
                .find_map(|(area, target)| {
                    matches!(target, Target::ConnectionRow(_)).then_some(*area)
                })
                .unwrap();
            ui.mouse(click(header));
            render(&ui, width, 30);
            assert!(!ui
                .hits
                .borrow()
                .iter()
                .any(|(_, target)| matches!(target, Target::Connection(_))));
        }
    });
}
#[test]
fn mouse_navigation_actions_scrolling_and_modal_capture() {
    let mut ui = sample();
    render(&ui, 120, 36);
    let rect = ui
        .hits
        .borrow()
        .iter()
        .find(|(_, hit)| matches!(hit, Target::Page(PROFILES)))
        .unwrap()
        .0;
    ui.mouse(click(rect));
    assert_eq!(ui.page, PROFILES);
    render(&ui, 120, 36);
    let rect = ui
        .hits
        .borrow()
        .iter()
        .find(|(_, hit)| matches!(hit, Target::Row(1)))
        .unwrap()
        .0;
    ui.mouse(click(rect));
    assert_eq!(ui.selected_profile, 1);
    assert!(matches!(
        ui.key(event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)),
        Input::Run(Action::Stop(name), _) if name == "proxy-01"
    ));
    for _ in 0..20 {
        ui.mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 50,
            row: 15,
            modifiers: KeyModifiers::NONE,
        });
    }
    assert_eq!(ui.selected_profile, 21);
    render(&ui, 120, 36);
    assert!(ui
        .hits
        .borrow()
        .iter()
        .any(|(_, hit)| matches!(hit, Target::Row(21))));
    ui.prompt(Prompt::Shutdown);
    let before = ui.page;
    ui.mouse(click(Rect::new(1, 1, 1, 1)));
    assert_eq!(ui.page, before);
    assert!(ui.prompt.is_some());
}
#[test]
fn overview_resizes_follows_active_profile_and_palette_runs_commands() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = sample();
        let text = screen(&render(&ui, 140, 40));
        for value in [
            "1 Overview",
            "8 Profiles",
            "Connected",
            "proxy-00",
            "SOCKS5 127.0.0.1:7890",
            "1h02m",
        ] {
            assert!(text.contains(value), "{value}");
        }
        for (width, height) in [(1, 1), (20, 6), (60, 20), (90, 24)] {
            render(&ui, width, height);
        }
        // c toggles the active profile from any page except Profiles.
        assert!(matches!(
            ui.key(event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)),
            Input::Run(Action::Stop(name), _) if name == "proxy-00"
        ));
        ui.key(event::KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE));
        for c in "node test".chars() {
            ui.key(event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        render(&ui, 100, 30);
        assert!(matches!(
            ui.key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Input::Run(Action::Diagnostics(name), _) if name == "proxy-00"
        ));
        assert!(ui.palette.is_none());
        // Profiles (8) selects a profile with Enter to make it active everywhere.
        ui.key(event::KeyEvent::new(KeyCode::Char('8'), KeyModifiers::NONE));
        ui.key(event::KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        ui.key(event::KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        ui.key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        ui.key(event::KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE));
        assert_eq!(ui.active_core().unwrap().instance.name, "proxy-02");
        assert_eq!(ui.page, OVERVIEW);
        if std::env::var_os("ASTRA_TUI_PREVIEW").is_some() {
            ui.page = OVERVIEW;
            let terminal = render(&ui, 140, 40);
            let cells: Vec<_> = terminal.backend().buffer().content.iter().map(|cell| serde_json::json!({"text":cell.symbol(),"fg":format!("{:?}",cell.fg),"bg":format!("{:?}",cell.bg)})).collect();
            std::fs::write(
                concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/tui-preview.json"),
                serde_json::to_vec(&cells).unwrap(),
            )
            .unwrap();
        }
    });
}
#[tokio::test]
async fn overview_opens_network_tools_and_esc_returns_to_overview() {
    let mut ui = sample();
    let press = |ui: &mut Ui, code| ui.key(event::KeyEvent::new(code, KeyModifiers::NONE));
    let Input::Run(action, _) = press(&mut ui, KeyCode::Char('N')) else {
        panic!("N should open network tools")
    };
    assert!(matches!(&action, Action::Diagnostics(name) if name == "proxy-00"));
    ui.execute(std::path::Path::new("unused-overview.sock"), action, None)
        .await;
    let view = ui
        .overlays
        .diagnostics
        .as_ref()
        .expect("network tools open");
    assert!(view.handles_escape(), "opens straight into the tools page");
    assert!(!ui.overlays.open_nettools, "the request flag is consumed");
    let text = crate::i18n::with_language(crate::i18n::Language::English, || {
        screen(&render(&ui, 120, 30))
    });
    assert!(
        text.contains("Network tools") && text.contains("Egress"),
        "{text}"
    );
    press(&mut ui, KeyCode::Esc);
    // The Overview card offers the same entry as a button.
    render(&ui, 140, 40);
    let button = ui
        .hits
        .borrow()
        .iter()
        .find(|(_, hit)| matches!(hit, Target::NetTools))
        .map(|(rect, _)| *rect)
        .expect("network tools button on Overview");
    let click = ui.mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: button.x,
        row: button.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(matches!(click, Input::Run(Action::Diagnostics(_), _)) && ui.overlays.open_nettools);
    ui.overlays.open_nettools = false;
    assert!(ui.overlays.diagnostics.is_none());
    assert_eq!(ui.page, OVERVIEW);
    for live in [false, true] {
        let mut controls = if live { live_sample() } else { sample() };
        controls.focus.region = focus::Region::Controls;
        controls.focus.cursor = if live { 6 } else { 0 };
        assert!(matches!(
            press(&mut controls, KeyCode::Enter),
            Input::Run(Action::Diagnostics(_), _)
        ));
        assert!(controls.overlays.open_nettools);
        press(&mut controls, KeyCode::Right);
        assert!(matches!(
            press(&mut controls, KeyCode::Enter),
            Input::Run(Action::Stop(_), _)
        ));
    }
    // D still opens the node list, where n reaches the same tools.
    let Input::Run(action, _) = press(&mut ui, KeyCode::Char('D')) else {
        panic!()
    };
    ui.execute(std::path::Path::new("unused-overview.sock"), action, None)
        .await;
    assert!(!ui.overlays.diagnostics.as_ref().unwrap().handles_escape());
}
#[test]
fn overview_group_column_folds_out_nodes_without_leaving_overview() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        use astra_model::runtime::{Command, Member};
        let mut ui = live_sample();
        let mut snapshot = ui.live().unwrap().clone();
        snapshot.groups[0].members.push(Member {
            name: "HK-02".into(),
            delay_ms: Some(55),
            alive: Some(true),
        });
        ui.accept_runtime("proxy-00".into(), snapshot);
        let key = |ui: &mut Ui, code| ui.key(event::KeyEvent::new(code, KeyModifiers::NONE));
        let _ = render(&ui, 140, 40);
        // Arrows belong to the connections until Tab moves focus to the group column.
        key(&mut ui, KeyCode::Tab);
        assert_eq!(ui.focus.region, focus::Region::Secondary);
        key(&mut ui, KeyCode::Right);
        assert_eq!(ui.overview_unfolded.as_deref(), Some("PROXY"));
        let text = screen(&render(&ui, 140, 40));
        assert!(text.contains("▾PROXY"), "group did not unfold: {text}");
        assert!(text.contains("✓ AJP-80-Direct-Vision"));
        assert!(text.contains("HK-02"));
        key(&mut ui, KeyCode::Left);
        assert_eq!(ui.overview_unfolded, None);
        key(&mut ui, KeyCode::Right);
        key(&mut ui, KeyCode::Down);
        key(&mut ui, KeyCode::Down);
        assert_eq!(ui.overview_group_row(), (0, Some(1)));
        let input = key(&mut ui, KeyCode::Enter);
        assert!(matches!(
            input,
            Input::Run(Action::Runtime { command: Command::Select { ref member, .. }, .. }, _)
                if member == "HK-02"
        ));
        assert_eq!(ui.page, OVERVIEW);
        assert_eq!(ui.overview_unfolded, None);
        assert!(ui.runtime_picker.is_none());
        assert_eq!(ui.overview_group_row(), (0, None));
        // ↓ past the folded group reaches the next group.
        key(&mut ui, KeyCode::Down);
        assert_eq!(ui.overview_group_row(), (1, None));
        // A mouse click on a group row unfolds it in place too.
        let _ = render(&ui, 140, 40);
        let rect = ui
            .hits
            .borrow()
            .iter()
            .find_map(|(rect, target)| matches!(target, Target::Group(0)).then_some(*rect))
            .unwrap();
        ui.mouse(click(rect));
        assert_eq!(ui.page, OVERVIEW);
        assert_eq!(ui.overview_unfolded.as_deref(), Some("PROXY"));
    });
}

fn dns_sample() -> Ui {
    use astra_model::runtime::{Coverage, DnsQuery, DnsQueryLog, RuntimeTelemetry};
    let mut ui = live_sample();
    ui.runtime.telemetry = Some(RuntimeTelemetry {
        host_boot_id: "dns-test".into(),
        coverage: Coverage::Complete,
        dns_resolver: Some(Box::new(astra_model::runtime::DnsResolverStatus {
            enabled: true,
            fake_ip: true,
            listen: vec!["127.0.0.1:1053".parse().unwrap()],
            proxy_nameserver: vec![astra_model::runtime::DnsServer {
                address: "https://resolver.example/dns-query".into(),
                transport: "DoH".into(),
            }],
            fallback: vec![astra_model::runtime::DnsServer {
                address: "tls://1.1.1.1:853".into(),
                transport: "DoT".into(),
            }],
            direct_nameserver: vec![astra_model::runtime::DnsServer {
                address: "https://192.0.2.53/dns-query".into(),
                transport: "DoH".into(),
            }],
            ..Default::default()
        })),
        dns: Some(Box::new(DnsQueryLog {
            records: (1..=40)
                .rev()
                .map(|id| DnsQuery {
                    resolver: "resolver".into(),
                    id,
                    timestamp_ms: 1_800_000_000_000 + id,
                    domain: format!("query-{id}.example"),
                    query_type: "A".into(),
                    source: "cache".into(),
                    status: "NoError".into(),
                    answers: vec!["query.example. A TTL=60 203.0.113.1".into()],
                    duration_us: 250,
                    ..Default::default()
                })
                .collect(),
            truncated: false,
        })),
        ..Default::default()
    });
    ui
}

#[test]
fn dns_query_form_keeps_input_local_and_displays_settings_errors_and_answers() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = dns_sample();
        let key = |code| event::KeyEvent::new(code, KeyModifiers::NONE);
        ui.navigate(shell::DNS);
        let text = screen(&render(&ui, 160, 45));
        for label in [
            "Current DNS",
            "DoH",
            "resolver.example/dns-query",
            "Fake IP",
        ] {
            assert!(text.contains(label), "{label}");
        }
        ui.key(key(KeyCode::Char('s')));
        let text = screen(&render(&ui, 100, 30));
        assert!(text.contains("DoT tls://1.1.1.1:853"));
        assert!(text.contains("Direct DNS upstream"));
        assert!(text.contains("https://192.0.2.53/dns-query"));
        assert!(text.contains("127.0.0.1:1053"));
        ui.key(key(KeyCode::Esc));
        assert!(!ui.dns_state.status_open);
        ui.key(key(KeyCode::Char('n')));
        assert!(ui.dns_state.query_open);
        ui.key(event::KeyEvent::new(
            KeyCode::Char('u'),
            KeyModifiers::CONTROL,
        ));
        for c in "query-1234.example".chars() {
            ui.key(key(KeyCode::Char(c)));
        }
        assert_eq!(ui.page, shell::DNS);
        assert_eq!(ui.dns_state.target, "query-1234.example");
        ui.key(key(KeyCode::Tab));
        ui.key(key(KeyCode::Right));
        assert_eq!(
            crate::client::nettools::RECORDS[ui.dns_state.record],
            "AAAA"
        );
        ui.key(key(KeyCode::Enter));
        assert!(ui.dns_query_running(), "{:?}", ui.dns_state.query_error);
        ui.key(event::KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::CONTROL,
        ));
        assert!(!ui.dns_query_running());
        ui.dns_state.target = "bad name".into();
        ui.key(key(KeyCode::Enter));
        assert!(screen(&render(&ui, 100, 30)).contains("Enter a valid DNS name"));
        ui.dns_state.query_error = None;
        let mut view = crate::client::nettools::View::new(
            std::path::Path::new("unused.sock"),
            "proxy-00".into(),
            &[],
        );
        view.kind = crate::client::nettools::Kind::Dns;
        view.target = "example.com".into();
        view.attempts.push(astra_model::nettool::Attempt {
            seq: 1,
            rtt_ms: Some(1.0),
            detail: "example.com. A 198.18.0.1".into(),
            error: None,
        });
        ui.dns_state.query = Some(Box::new(view));
        assert!(screen(&render(&ui, 160, 45)).contains("198.18.0.1"));
        for (width, height) in [(100, 30), (80, 24), (60, 20), (35, 12), (12, 5)] {
            render(&ui, width, height);
        }
        ui.key(key(KeyCode::Esc));
        assert!(!ui.dns_state.query_open);
        assert_eq!(ui.page, shell::DNS);
    });
}

#[test]
fn dns_preview_opens_details_and_does_not_displace_connections_or_snapshot() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = dns_sample();
        let terminal = render(&ui, 160, 45);
        let text = screen(&terminal);
        assert!(text.contains("Live connections"));
        assert!(text.contains("Snapshot"));
        assert!(text.contains("DNS queries"));
        assert!(text.contains("query-40.example"));
        // Click the preview row using the rendered cell coordinates.
        let buffer = terminal.backend().buffer();
        let mut target = None;
        for y in 0..45 {
            for x in 95..145 {
                let row: String = (x..160).map(|c| buffer[(c, y)].symbol()).collect();
                if row.starts_with("query-40.example") {
                    target = Some(Rect::new(x, y, 1, 1));
                    break;
                }
            }
        }
        ui.mouse(click(target.expect("DNS preview in the lower right")));
        assert_eq!(ui.page, shell::DNS);
        assert!(ui.dns_state.detail);
        assert_eq!(ui.dns_state.selected.as_ref().unwrap().1, 40);
        assert!(screen(&render(&ui, 160, 45)).contains("203.0.113.1"));
    });
}

#[test]
fn dns_filter_pause_navigation_and_identity_reset() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = dns_sample();
        let key = |code| event::KeyEvent::new(code, KeyModifiers::NONE);
        ui.key(key(KeyCode::Char('4')));
        assert_eq!(ui.page, shell::DNS);
        ui.key(key(KeyCode::Char('/')));
        assert!(ui.dns_state.filtering);
        for c in "query-3".chars() {
            ui.key(key(KeyCode::Char(c)));
        }
        assert_eq!(
            ui.page,
            shell::DNS,
            "digits in the filter must not navigate"
        );
        assert!(ui
            .dns_rows()
            .iter()
            .all(|row| row.domain.contains("query-3")));
        ui.key(key(KeyCode::Enter));
        ui.key(key(KeyCode::Char(' ')));
        assert!(ui.dns_state.frozen.is_some());
        assert!(!ui.connections_paused());
        ui.runtime
            .telemetry
            .as_mut()
            .unwrap()
            .dns
            .as_mut()
            .unwrap()
            .records
            .clear();
        assert!(!ui.dns_rows().is_empty());
        ui.key(key(KeyCode::End));
        assert_eq!(ui.dns_selected_index(), ui.dns_rows().len() - 1);
        ui.key(key(KeyCode::Enter));
        assert!(ui.dns_state.detail);
        let domain = ui.dns_state.detail_record.as_ref().unwrap().domain.clone();
        ui.dns_state.frozen.as_mut().unwrap().records.clear();
        assert!(
            screen(&render(&ui, 100, 30)).contains(&domain),
            "open details survive history eviction"
        );
        ui.key(key(KeyCode::Esc));
        assert!(!ui.dns_state.detail);
        ui.key(key(KeyCode::Esc));
        assert!(ui.dns_state.filter.is_empty());
        ui.key(key(KeyCode::Char(' ')));
        assert!(ui.dns_rows().is_empty());
        ui.reset_runtime_identity();
        assert!(ui.dns_state.frozen.is_none());
        assert!(ui.dns_state.selected.is_none());
    });
}

#[test]
fn dns_page_handles_small_sizes_empty_and_older_cores() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = dns_sample();
        ui.navigate(shell::DNS);
        for (width, height) in [(160, 45), (100, 30), (80, 24), (60, 20), (35, 12), (12, 5)] {
            render(&ui, width, height);
            ui.dns_state.detail = true;
            render(&ui, width, height);
            ui.dns_state.detail = false;
        }
        ui.runtime
            .telemetry
            .as_mut()
            .unwrap()
            .dns
            .as_mut()
            .unwrap()
            .records
            .clear();
        assert!(screen(&render(&ui, 100, 30)).contains("No DNS queries yet"));
        ui.runtime.telemetry.as_mut().unwrap().dns = None;
        assert!(screen(&render(&ui, 100, 30)).contains("DNS history unavailable"));
        ui.runtime.error = "offline".into();
        assert!(screen(&render(&ui, 100, 30)).contains("Reconnecting"));
    });
}

#[test]
fn reordered_dns_page_keeps_shortcuts_tabs_and_palette_consistent() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        use super::super::shell::{CONNECTIONS, DNS, LOGS, NODES, RULES, SETTINGS};
        let mut ui = dns_sample();
        for (key, page) in [
            ('4', DNS),
            ('5', NODES),
            ('6', RULES),
            ('7', LOGS),
            ('8', PROFILES),
            ('9', SETTINGS),
        ] {
            ui.key(event::KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE));
            assert_eq!(ui.page, page);
        }
        ui.navigate(CONNECTIONS);
        ui.palette = Some(super::super::shell::Palette::default());
        ui.palette.as_mut().unwrap().query = "DNS queries 4".into();
        ui.key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(ui.page, DNS);
        ui.navigate(CONNECTIONS);
        ui.palette = None;
        let help = ui.command_help();
        for label in [
            "4  DNS queries",
            "5  Nodes",
            "6  Rules",
            "7  Logs",
            "8  Profiles",
            "9  Settings",
        ] {
            assert!(help.contains(label), "{label}");
        }
        let screen = screen(&render(&ui, 160, 35));
        assert!(screen.find("3 Connections").unwrap() < screen.find("4 DNS queries").unwrap());
        assert!(screen.find("4 DNS queries").unwrap() < screen.find("5 Nodes").unwrap());
        assert!(screen.find("5 Nodes").unwrap() < screen.find("6 Rules").unwrap());
        let tab = ui
            .hits
            .borrow()
            .iter()
            .find_map(|(rect, target)| matches!(target, Target::Page(DNS)).then_some(*rect))
            .unwrap();
        ui.mouse(click(tab));
        assert_eq!(ui.page, DNS);
    });
}

#[test]
fn chain_snapshot_follows_focus_and_never_rewrites_captured_connections() {
    use astra_model::runtime::{ChainHop, ChainPath, ChainTelemetry, Coverage, RuntimeTelemetry};
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = live_sample();
        let path = |prefix: &str| ChainPath {
            status: "proxy".into(),
            hops: (0..4)
                .map(|index| ChainHop {
                    name: format!("{prefix}{index}"),
                    protocol: "SOCKS5".into(),
                })
                .collect(),
            ..Default::default()
        };
        ui.runtime.telemetry = Some(RuntimeTelemetry {
            coverage: Coverage::Complete,
            chains: Some(Box::new(ChainTelemetry {
                connections: [(1, path("old"))].into(),
                previews: [("PROXY".into(), path("new"))].into(),
            })),
            ..Default::default()
        });
        ui.select_connection_row_key(ConnectionRowKey::Connection(1));
        ui.focus.region = focus::Region::Main;
        let text = screen(&render(&ui, 150, 70));
        assert!(text.contains("Actual connection"));
        assert!(text.contains("entry  old0"));
        assert!(text.contains("relay  old1"));
        assert!(text.contains("relay  old2"));
        assert!(text.contains("exit  old3"));
        assert!(!text.contains("entry  new0"));
        ui.focus.region = focus::Region::Secondary;
        ui.select_proxy_group("PROXY");
        let text = screen(&render(&ui, 150, 70));
        assert!(text.contains("Path preview"));
        assert!(text.contains("entry  new0"));
        for (width, height) in [(120, 24), (140, 40), (70, 20), (20, 8)] {
            let _ = render(&ui, width, height);
        }
        ui.runtime.telemetry = None;
        assert!(screen(&render(&ui, 150, 70)).contains("Proxy path unavailable"));
    });
}

fn render_with_palette(ui: &Ui, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| {
            ui.render(f);
            ui.apply_palette(f);
        })
        .unwrap();
    terminal
}

fn readable_screen(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buffer.area.height {
        let mut x = 0;
        while x < buffer.area.width {
            let sym = buffer[(x, y)].symbol();
            out.push_str(sym);
            x += crate::kit::text::width(sym).max(1) as u16;
        }
        out.push('\n');
    }
    out
}

#[test]
fn overview_track_c_polish_locales_and_matrix() {
    use crate::i18n::{with_language, Language};
    with_language(Language::English, || {
        let mut ui = live_sample();
        for (w, h) in [(70, 24), (80, 24), (120, 36), (140, 40), (24, 8)] {
            let text = screen(&render(&ui, w, h));
            assert!(!text.contains("●G") && !text.contains("●R") && !text.contains("●Y"));
            assert!(!text.contains("p switch"));
        }
        let wide = screen(&render(&ui, 140, 40));
        assert!(wide.contains("Live connections"));
        assert!(wide.contains("Snapshot"));
        assert!(wide.contains("Controls"));
        assert!(wide.contains("Proxy groups · 2"));
        assert!(wide.contains("Proxy ") && wide.contains("Direct "));
        assert!(wide.contains("7 profiles") && wide.contains("b period"));
        assert!(!wide.contains("LIVE CONNECTIONS") && !wide.contains("SNAPSHOT"));

        let medium = screen(&render(&ui, 80, 24));
        assert!(medium.contains("Live connections"));
        assert!(medium.contains("Controls"));
        assert!(medium.contains("Proxy groups · 2"));

        // Attention panel uses Tone icon + 6 logs (no ▌ or L logs).
        ui.rows[0].state = "Exited(1)".into();
        ui.rows[0].pid = None;
        let crashed = screen(&render(&ui, 140, 40));
        assert!(crashed.contains("✗") && crashed.contains("6 logs"));
        assert!(!crashed.contains("▌") && !crashed.contains("L logs"));
        assert!(crashed.contains("Connections appear after connecting."));
        assert!(crashed.contains("c connect"));
    });

    with_language(Language::Simplified, || {
        let ui = live_sample();
        for (w, h) in [(70, 24), (80, 24), (120, 36), (140, 40), (24, 8)] {
            let _ = render(&ui, w, h);
        }
        let wide = readable_screen(&render(&ui, 140, 40));
        for expected in [
            "实时连接",
            "快照",
            "控制",
            "代理组 · 2",
            "代理",
            "直连",
            "7 配置档",
            "b 周期",
        ] {
            assert!(wide.contains(expected), "missing {expected} in:\n{wide}");
        }
        for forbidden in [
            "Live connections",
            "LIVE CONNECTIONS",
            "Snapshot",
            "SNAPSHOT",
            "Controls",
            "CONTROLS",
            "Proxy groups",
            "PROXY GROUPS",
            "p switch",
        ] {
            assert!(
                !wide.contains(forbidden),
                "unexpected {forbidden} in:\n{wide}"
            );
        }
    });
}

#[test]
fn overview_group_rows_align_cjk_and_emoji_names_by_cells() {
    use astra_model::runtime::{Group, Member};
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = live_sample();
        let mut snapshot = ui.live().unwrap().clone();
        snapshot.groups = vec![
            Group {
                name: "🇯🇵 东京-01".into(),
                mode: "select".into(),
                selected: Some("node-a".into()),
                testing: false,
                members: vec![Member {
                    name: "node-a".into(),
                    delay_ms: Some(40),
                    alive: Some(true),
                }],
            },
            Group {
                name: "Singapore 02".into(),
                mode: "select".into(),
                selected: Some("node-b".into()),
                testing: false,
                members: vec![Member {
                    name: "node-b".into(),
                    delay_ms: Some(110),
                    alive: Some(true),
                }],
            },
            Group {
                name: "香港 IPLC 03".into(),
                mode: "select".into(),
                selected: Some("node-c".into()),
                testing: false,
                members: vec![Member {
                    name: "node-c".into(),
                    delay_ms: Some(220),
                    alive: Some(true),
                }],
            },
        ];
        ui.accept_runtime("proxy-00".into(), snapshot);
        for (width, height) in [(140, 40), (80, 24)] {
            let terminal = render(&ui, width, height);
            let buffer = terminal.backend().buffer();
            let arrow_xs: Vec<u16> = ["node-a", "node-b", "node-c"]
                .iter()
                .map(|needle| {
                    (0..height)
                        .find_map(|y| {
                            let row: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
                            row.contains(needle)
                                .then(|| (0..width).find(|&x| buffer[(x, y)].symbol() == "→"))
                                .flatten()
                        })
                        .unwrap_or_else(|| panic!("missing {needle} at {width}x{height}"))
                })
                .collect();
            assert_eq!(
                arrow_xs[0], arrow_xs[1],
                "CJK/emoji group alignment drift at {width}x{height}: {arrow_xs:?}"
            );
            assert_eq!(
                arrow_xs[1], arrow_xs[2],
                "CJK/emoji group alignment drift at {width}x{height}: {arrow_xs:?}"
            );
        }
    });
}

#[test]
fn overview_monochrome_reverses_selected_row_only_and_never_fresh_only() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = live_sample();
        // Mark id=2 (unselected) as fresh, keep id=1 selected.
        ui.select_connection_id(1);
        ui.live_state
            .fresh_connections
            .insert(2, Instant::now() + Duration::from_secs(30));
        ui.set_palette(BLUE, super::settings::ColorDepth::Monochrome);
        let terminal = render_with_palette(&ui, 140, 40);
        let buffer = terminal.backend().buffer();
        assert!(
            buffer
                .content
                .iter()
                .all(|c| c.fg == Color::Reset && c.bg == Color::Reset),
            "monochrome must clear all fg/bg colors"
        );
        let row_modifiers = |needle: &str| {
            (0..40)
                .find_map(|y| {
                    let line: String = (0..140).map(|x| buffer[(x, y)].symbol()).collect();
                    let byte_idx = line.find(needle)?;
                    let x = crate::kit::text::width(&line[..byte_idx]) as u16;
                    Some(buffer[(x, y)].modifier)
                })
                .unwrap_or_else(|| panic!("row not found: {needle}"))
        };
        assert!(
            row_modifiers("j-cn-live-comet").contains(Modifier::REVERSED),
            "selected row must be REVERSED in monochrome"
        );
        assert!(
            !row_modifiers("claude.ai").contains(Modifier::REVERSED),
            "fresh-only unselected row must not be REVERSED in monochrome"
        );

        // Ansi16 keeps no Rgb/Indexed colors and keeps selection distinguishable.
        ui.set_palette(BLUE, super::settings::ColorDepth::Ansi16);
        let terminal = render_with_palette(&ui, 140, 40);
        let buffer = terminal.backend().buffer();
        assert!(buffer.content.iter().all(|c| !matches!(
            c.fg,
            Color::Rgb(..) | Color::Indexed(..)
        ) && !matches!(
            c.bg,
            Color::Rgb(..) | Color::Indexed(..)
        )));
    });
}
