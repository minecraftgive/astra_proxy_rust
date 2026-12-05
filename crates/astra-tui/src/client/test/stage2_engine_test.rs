use crate::client::{
    activity::{extract_domain_suffix, quick_rule_spec, QuickRuleAction, QuickRuleDimension},
    navigation::{self, responsive_layout, ResponsiveLayout},
    protocol::{events, log_chunk, Action, Instance, Remedy, Row},
    proxies::{validate_chain_hops, ProxySortOrder},
    rules::DRY_RUN_DEBOUNCE,
    settings::{socket_path_byte_check, SETTINGS_CATEGORIES, UNIX_SOCKET_MAX_BYTES},
    state::{Client, Input, Prompt, SPARKLINE_SAMPLES},
    undo::{InverseRuntimeOp, ToastKind, TransientUndo},
    wizard::{should_trigger_onboarding, WizardImportMethod, WizardStep},
};
use astra_ipc::management::v2::{
    self as v, ConfigRevisionInfo, EventBatch, HealthCheckItem, HealthReport, HealthSeverity,
    InboundTakeover, InstanceDetails, LogChunkReply, LogCursor,
};
use astra_model::control::ConnectionInspection;
use astra_model::runtime::{
    Command, Connection, Coverage, Group, Member, Mode, ProcessMetrics, RuntimeTelemetry,
    RuntimeView, Snapshot, TelemetryFrame,
};
use astra_model::ProcessInfo;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn sample_client_with_profile() -> Client {
    let mut client = Client::new();
    client.rows = vec![Row {
        instance: Instance {
            name: "proxy".into(),
            config: PathBuf::from("proxy.toml"),
        },
        pid: Some(777),
        state: "Running".into(),
        uptime: 10,
        changed: false,
    }];
    client.active_profile = Some("proxy".into());
    client
}

fn sample_frame(seq: u64, upload_bps: u64, download_bps: u64, cpu_percent: f64) -> TelemetryFrame {
    TelemetryFrame {
        sampled_at_ms: seq * 500,
        process: ProcessMetrics {
            cpu_percent: Some(cpu_percent),
            rss_bytes: Some(12 * 1024 * 1024),
            vms_bytes: Some(64 * 1024 * 1024),
        },
        upload_bps,
        download_bps,
        view: RuntimeView {
            snapshot: Snapshot {
                pid: 777,
                mode: Mode::Rule,
                system_proxy: true,
                tun: false,
                allow_lan: false,
                groups: vec![Group {
                    name: "PROXY".into(),
                    mode: "select".into(),
                    selected: Some("hk-1".into()),
                    testing: false,
                    members: vec![
                        Member {
                            name: "jp-1".into(),
                            delay_ms: Some(120),
                            alive: Some(true),
                        },
                        Member {
                            name: "hk-1".into(),
                            delay_ms: Some(30),
                            alive: Some(true),
                        },
                        Member {
                            name: "dead-1".into(),
                            delay_ms: Some(10),
                            alive: Some(false),
                        },
                    ],
                }],
                connections: vec![Connection {
                    id: 99,
                    source: Some("127.0.0.1:50000".into()),
                    process: Some(ProcessInfo {
                        pid: 1234,
                        name: "curl".into(),
                        path: "/usr/bin/curl".into(),
                    }),
                    host: "198.18.0.5".into(),
                    port: 443,
                    network: "Tcp".into(),
                    inbound: "mixed".into(),
                    outbound: "hk-1".into(),
                    upload: 100,
                    download: 200,
                    elapsed_ms: 500,
                }],
                ..Default::default()
            },
            telemetry: Some(RuntimeTelemetry {
                host_boot_id: "boot-1".into(),
                sample_sequence: seq,
                sample_elapsed_ms: seq * 500,
                coverage: Coverage::Complete,
                ..Default::default()
            }),
        },
    }
}

#[test]
fn telemetry_frame_populates_process_metrics_and_24_sample_sparkline_ring() {
    let mut client = sample_client_with_profile();
    for seq in 1..=30u64 {
        client.accept_telemetry_frame(
            "proxy".into(),
            sample_frame(seq, seq * 100, seq * 200, 4.5),
        );
    }
    assert_eq!(client.runtime.process_metrics.unwrap().cpu_percent, Some(4.5));
    assert_eq!(
        client.runtime.process_metrics.unwrap().rss_bytes,
        Some(12 * 1024 * 1024)
    );
    assert_eq!(client.runtime.rates, [3000, 6000]);
    assert_eq!(client.runtime.history[0].len(), SPARKLINE_SAMPLES);
    assert_eq!(client.runtime.history[1].len(), SPARKLINE_SAMPLES);
    assert_eq!(client.runtime.history[0].front().copied(), Some(700));
    assert_eq!(client.runtime.history[0].back().copied(), Some(3000));
}

#[test]
fn transient_undo_records_inverse_ops_and_respects_8s_expiry() {
    let mut client = sample_client_with_profile();
    client.accept_telemetry_frame("proxy".into(), sample_frame(1, 10, 20, 1.0));

    let Input::Run(Action::Runtime { command, .. }, _) = client.cycle_mode() else {
        panic!("expected SetMode runtime action");
    };
    assert!(matches!(command, Command::SetMode(Mode::Global)));
    assert_eq!(
        client.toast.as_ref().map(|t| t.kind),
        Some(ToastKind::TransientUndo)
    );
    assert!(client.transient_undo_remaining_secs().is_some());

    let Input::Run(
        Action::Runtime {
            command: undo_cmd,
            expected_pid,
            ..
        },
        _,
    ) = client.trigger_transient_undo()
    else {
        panic!("expected undo runtime action");
    };
    assert_eq!(expected_pid, Some(777));
    assert!(matches!(undo_cmd, Command::SetMode(Mode::Rule)));

    let _ = client.toggle_inbound_system_proxy();
    assert!(matches!(
        client.transient_undo.as_ref().map(|u| &u.inverse),
        Some(InverseRuntimeOp::InboundTakeover {
            previous: InboundTakeover {
                system_proxy: true,
                ..
            },
            ..
        })
    ));

    let mut expired = TransientUndo::new(
        "expired",
        InverseRuntimeOp::SetMode {
            instance: "proxy".into(),
            previous_mode: Mode::Rule,
        },
    );
    expired.expires_at = Instant::now() - Duration::from_secs(1);
    client.transient_undo = Some(expired);
    assert!(client.expire_transient_undo());
    assert!(matches!(client.trigger_transient_undo(), Input::Idle));
}

#[test]
fn persistent_rollback_tracks_history_revisions_for_ctrl_z_and_picker() {
    let mut client = sample_client_with_profile();
    assert!(matches!(
        client.open_history_picker(),
        Input::Run(Action::ConfigHistory(name), None) if name == "proxy"
    ));
    assert!(client.persistent_rollback.picker_open);
    client.persistent_rollback.set_revisions(
        "proxy".into(),
        vec![
            ConfigRevisionInfo {
                revision: 5,
                created_at_ms: 200,
                summary: "latest".into(),
                files: vec!["proxy.toml".into()],
            },
            ConfigRevisionInfo {
                revision: 4,
                created_at_ms: 100,
                summary: "previous".into(),
                files: vec!["proxy.toml".into()],
            },
        ],
    );
    assert!(matches!(
        client.ctrl_z_rollback(),
        Input::Run(Action::Rollback { name, revision: 4 }, None) if name == "proxy"
    ));
}

#[test]
fn onboarding_wizard_triggers_for_empty_or_nodeless_profiles_and_connects_after_import() {
    let mut details = HashMap::new();
    assert!(should_trigger_onboarding(&[], &details, None));

    let rows = vec![Row {
        instance: Instance {
            name: "default".into(),
            config: PathBuf::from("default.toml"),
        },
        pid: None,
        state: "Stopped".into(),
        uptime: 0,
        changed: false,
    }];
    details.insert(
        "default".into(),
        InstanceDetails {
            outbound_count: 0,
            config_unavailable: false,
            ..Default::default()
        },
    );
    assert!(should_trigger_onboarding(&rows, &details, Some("default")));
    details.get_mut("default").unwrap().config_unavailable = true;
    assert!(!should_trigger_onboarding(&rows, &details, Some("default")));

    let mut client = Client::new();
    client.open_wizard();
    assert!(client.wizard.open);
    assert_eq!(client.wizard.step, WizardStep::ImportSource);
    client.wizard.method = WizardImportMethod::SubscriptionUrl;
    client.wizard.source_input = "https://example.com/sub".into();
    assert!(matches!(
        client.wizard_preview_import(),
        Input::Run(Action::PreviewImport(_), None)
    ));
    client.wizard.next_step();
    assert_eq!(client.wizard.step, WizardStep::InboundTakeover);
    client.wizard.takeover.tun = true;
    client.wizard.next_step();
    assert_eq!(client.wizard.step, WizardStep::Complete);

    let Input::Run(
        Action::ImportSource {
            name,
            activate: true,
            ..
        },
        None,
    ) = client.wizard_complete()
    else {
        panic!("expected ImportSource action");
    };
    assert_eq!(name, "default");
    assert!(matches!(
        client.pending_post_save_action,
        Some(Action::Connect {
            takeover: Some(InboundTakeover { tun: true, .. }),
            ..
        })
    ));
}

#[test]
fn proxies_sorting_fastest_and_chain_quic_hop1_validation() {
    let mut client = sample_client_with_profile();
    client.accept_telemetry_frame("proxy".into(), sample_frame(1, 10, 20, 1.0));

    let group = client.selected_proxy_group().unwrap().clone();
    client.proxies.sort = ProxySortOrder::LatencyAsc;
    let sorted = client.proxies.sorted_members(&group);
    assert_eq!(
        sorted.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        ["hk-1", "jp-1", "dead-1"]
    );

    assert!(matches!(
        client.select_fastest_in_selected_group(),
        Input::Run(Action::Runtime { command: Command::SelectFastest { group }, .. }, None) if group == "PROXY"
    ));
    assert!(client.transient_undo.is_some());

    assert!(validate_chain_hops(&[
        ("hy2-entry".into(), "hysteria2".into()),
        ("vless-exit".into(), "vless".into()),
    ])
    .is_ok());

    client.proxies.chain_editor.open_for(
        "PROXY",
        vec![
            ("hy2-entry".into(), "hysteria2".into()),
            ("vless-exit".into(), "vless".into()),
        ],
    );
    assert!(client.proxies.chain_editor.move_down());
    assert!(client.proxies.chain_editor.validation_error.is_some());
    assert!(matches!(client.apply_chain_editor(), Input::Idle));
    assert!(client.proxies.chain_editor.open);

    assert!(client.proxies.chain_editor.move_up());
    assert!(client.proxies.chain_editor.validation_error.is_none());
    assert!(matches!(
        client.apply_chain_editor(),
        Input::Run(Action::Runtime { command: Command::SetChain { .. }, .. }, None)
    ));
}

#[test]
fn activity_quick_rule_inspection_and_jump_to_rule_work_together() {
    assert_eq!(
        extract_domain_suffix("api.sub.Example.COM."),
        Some("example.com".into())
    );
    assert_eq!(extract_domain_suffix("198.18.0.5"), None);

    let mut client = sample_client_with_profile();
    client.accept_telemetry_frame("proxy".into(), sample_frame(1, 10, 20, 1.0));
    let conn = client.selected_connection().unwrap().clone();
    let inspection = ConnectionInspection {
        pid: 777,
        boot_id: "boot-1".into(),
        connection: conn.clone(),
        fake_ip: Some("198.18.0.5".parse().unwrap()),
        real_destination: Some("1.2.3.4:443".into()),
        original_domain: Some("cdn.example.org".into()),
        rule_number: Some(3),
        rule_summary: Some("domain_suffix example.org -> PROXY".into()),
        condition: None,
        chain: None,
    };
    client.activity.inspected_id = Some(conn.id);
    client.activity.inspected = Some(inspection.clone());

    let domain_rule = quick_rule_spec(
        &conn,
        Some(&inspection),
        QuickRuleDimension::DomainSuffix,
        QuickRuleAction::Direct,
    )
    .unwrap();
    assert_eq!(domain_rule.kind, "domain_suffix");
    assert_eq!(domain_rule.value, "example.org");
    assert_eq!(domain_rule.action, "direct");

    client.toggle_quick_rule_dimension();
    let Input::Run(
        Action::AddRule {
            rule,
            position: Some(0),
            ..
        },
        None,
    ) = client.quick_create_rule(QuickRuleAction::Proxy)
    else {
        panic!("expected top-inserted AddRule");
    };
    assert_eq!(rule.kind, "process_name");
    assert_eq!(rule.value, "curl");
    assert_eq!(rule.action, "proxy:PROXY");

    let _ = client.jump_to_inspected_rule();
    assert_eq!(client.page, navigation::RULES);
    assert_eq!(client.rules.selected_rule_index, Some(2));
}

#[test]
fn rules_rejects_fake_ip_in_simulator_and_debounces_dry_run_save() {
    let mut client = sample_client_with_profile();
    client.rules.simulator.input = "198.18.0.42:443".into();
    assert!(matches!(client.submit_explain_simulator(), Input::Idle));
    assert!(client
        .rules
        .simulator
        .error
        .as_deref()
        .is_some_and(|e| e.contains("Fake-IP") || e.contains("198.18.0.0/15")));

    client.rules.simulator.input = "example.com:443".into();
    assert!(matches!(
        client.submit_explain_simulator(),
        Input::Run(Action::ExplainRoute { .. }, None)
    ));

    let t0 = Instant::now();
    client.rules.dry_run.dirty_since = Some(t0);
    assert!(!client.rules.dry_run.should_dispatch(123, t0));
    assert!(client
        .rules
        .dry_run
        .should_dispatch(123, t0 + DRY_RUN_DEBOUNCE));
    client.rules.dry_run.last_checked_hash = Some(123);
    assert!(!client
        .rules
        .dry_run
        .should_dispatch(123, t0 + DRY_RUN_DEBOUNCE));
}

#[test]
fn doctor_sorts_by_severity_tracks_incomplete_and_ignores_findings() {
    let mut client = sample_client_with_profile();
    client.doctor.set_report(HealthReport {
        instance: "proxy".into(),
        sampled_at_ms: 1000,
        incomplete: true,
        items: vec![
            HealthCheckItem {
                id: "ok-1".into(),
                severity: HealthSeverity::Ok,
                title: "DNS".into(),
                summary: "ok".into(),
                explanation: None,
                category: None,
                confidence: None,
                fix_id: None,
                fix_summary: None,
                fix_diff: None,
            },
            HealthCheckItem {
                id: "err-1".into(),
                severity: HealthSeverity::Error,
                title: "Port conflict".into(),
                summary: "7890 busy".into(),
                explanation: None,
                category: None,
                confidence: None,
                fix_id: Some("reallocate-port".into()),
                fix_summary: Some("7890 -> 7891".into()),
                fix_diff: Some("-mixed_listen = '127.0.0.1:7890'\n+mixed_listen = '127.0.0.1:7891'".into()),
            },
            HealthCheckItem {
                id: "warn-1".into(),
                severity: HealthSeverity::Warn,
                title: "GeoIP".into(),
                summary: "stale".into(),
                explanation: None,
                category: None,
                confidence: None,
                fix_id: None,
                fix_summary: None,
                fix_diff: None,
            },
        ],
    });
    assert!(client.doctor.is_incomplete());
    assert_eq!(client.doctor.counts(), (1, 1, 1));
    assert_eq!(client.doctor.selected_item().unwrap().id, "err-1");
    assert!(matches!(
        client.apply_selected_health_fix(),
        Input::Run(Action::ApplyFix { fix_id, .. }, None) if fix_id == "reallocate-port"
    ));

    client.ignore_selected_finding();
    assert_eq!(client.doctor.counts(), (1, 1, 0));
    assert_eq!(client.doctor.selected_item().unwrap().id, "warn-1");
}

#[test]
fn settings_and_navigation_layout_meet_spec_contracts() {
    assert_eq!(SETTINGS_CATEGORIES.len(), 5);
    assert_eq!(UNIX_SOCKET_MAX_BYTES, 104);
    let ok = PathBuf::from("/tmp/astra.sock");
    assert_eq!(socket_path_byte_check(&ok), (15, 104, true));
    let long = PathBuf::from(format!("/tmp/{}.sock", "a".repeat(100)));
    assert!(!socket_path_byte_check(&long).2);

    assert!(matches!(
        responsive_layout(120),
        ResponsiveLayout::Wide {
            left_percent: 34,
            right_percent: 66
        }
    ));
    assert!(matches!(
        responsive_layout(95),
        ResponsiveLayout::Compact {
            left_percent: 40,
            right_percent: 60
        }
    ));
    assert!(matches!(responsive_layout(72), ResponsiveLayout::SinglePane));
}

#[test]
fn api_remedy_reallocate_port_prompts_and_applies_without_killing_pids() {
    let mut client = sample_client_with_profile();
    let remedy = Remedy::ReallocatePort {
        instance: "proxy".into(),
        listener: "mixed_listen".into(),
        occupied_port: 7890,
        suggested_port: 7891,
        occupant_name: Some("clash".into()),
        occupant_pid: Some(123),
    };
    client.prompt(Prompt::Remedy(remedy));
    let Input::Run(
        Action::ReallocatePortAndConnect {
            name,
            listener,
            port,
        },
        _,
    ) = client.submit_prompt("yes".into()).unwrap()
    else {
        panic!("expected ReallocatePortAndConnect");
    };
    assert_eq!(name, "proxy");
    assert_eq!(listener, "mixed_listen");
    assert_eq!(port, 7891);
}

#[tokio::test]
async fn events_and_log_chunk_wire_queries_decode_v2_responses() {
    let fixture = crate::client::import::tests::Fixture::new();
    let socket = fixture.0.join("stage2-wire.sock");
    let listener = astra_platform::platform::LocalListener::bind(&socket).unwrap();

    let server = tokio::spawn(async move {
        // 1. Events query
        let (mut stream, _) = listener.accept().await.unwrap();
        let req: v::Request = astra_ipc::management::client::receive(&mut stream)
            .await
            .unwrap();
        assert!(matches!(
            req.body,
            v::RequestBody::Query(v::Query::Events {
                cursor: 10,
                wait_ms: 25_000,
            })
        ));
        astra_ipc::management::client::send(
            &mut stream,
            &v::Response::success(
                req.id,
                v::ResponseBody::Events(EventBatch {
                    cursor: 10,
                    events: Vec::new(),
                    resync_required: true,
                }),
            ),
        )
        .await
        .unwrap();

        // 2. LogChunk query
        let (mut stream, _) = listener.accept().await.unwrap();
        let req: v::Request = astra_ipc::management::client::receive(&mut stream)
            .await
            .unwrap();
        assert!(matches!(
            req.body,
            v::RequestBody::Query(v::Query::LogChunk {
                ref source,
                limit_bytes: Some(65_536),
                ..
            }) if source == "proxy"
        ));
        astra_ipc::management::client::send(
            &mut stream,
            &v::Response::success(
                req.id,
                v::ResponseBody::LogChunk(LogChunkReply {
                    waiting: false,
                    text: "INFO remote log\n".into(),
                    cursor: Some(LogCursor {
                        device: 1,
                        inode: 2,
                        offset: 16,
                    }),
                    reset: true,
                    skip_prefix: false,
                    more: false,
                    sessions: vec![],
                }),
            ),
        )
        .await
        .unwrap();
    });

    let batch = events(&socket, 10, 25_000).await.unwrap();
    assert_eq!(batch.cursor, 10);
    assert!(batch.resync_required);

    let chunk = log_chunk(&socket, "proxy".into(), None, None, Some(65_536), None)
        .await
        .unwrap();
    assert_eq!(chunk.text, "INFO remote log\n");
    assert_eq!(chunk.cursor.unwrap().offset, 16);

    server.await.unwrap();
}
