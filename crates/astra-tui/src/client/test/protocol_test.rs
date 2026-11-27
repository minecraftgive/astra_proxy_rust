use super::*;

fn runtime_wire_fixture() -> astra_model::runtime::RuntimeView {
    use astra_model::runtime::*;
    RuntimeView {
        snapshot: Snapshot {
            pid: 123,
            upload: 9_007_199_254_740_993,
            download: u64::MAX,
            connections: vec![Connection {
                id: 12,
                source: Some("123".into()),
                host: "456".into(),
                port: 53,
                network: "udp".into(),
                inbound: "789".into(),
                outbound: "12".into(),
                upload: 13,
                download: 14,
                elapsed_ms: 15,
            }],
            groups: vec![Group {
                name: "12".into(),
                mode: "select".into(),
                selected: Some("123".into()),
                testing: false,
                members: vec![Member {
                    name: "123".into(),
                    delay_ms: Some(12),
                    alive: Some(true),
                }],
            }],
            ..Default::default()
        },
        telemetry: Some(RuntimeTelemetry {
            host_boot_id: "123".into(),
            active_generation: Some(12),
            coverage: Coverage::Complete,
            sample_sequence: 13,
            sample_elapsed_ms: 14,
            sample_age_ms: 15,
            generations: vec![
                GenerationTelemetry {
                    generation: 12,
                    sample_age_ms: Some(13),
                    healthy: true,
                },
                GenerationTelemetry {
                    generation: 11,
                    sample_age_ms: None,
                    healthy: false,
                },
            ],
            connection_generations: [(12, 13)].into_iter().collect(),
            dns: Some(Box::new(DnsQueryLog {
                records: vec![DnsQuery {
                    resolver: "123".into(),
                    id: u64::MAX,
                    timestamp_ms: 1_800_000_000_012,
                    domain: "123".into(),
                    query_type: "TXT".into(),
                    source: "cache".into(),
                    upstream: Some("1.1.1.1:53".into()),
                    status: "NoError".into(),
                    answers: vec!["12".into(), "9007199254740993".into()],
                    duration_us: 12,
                    ..Default::default()
                }],
                truncated: false,
            })),
            dns_resolver: Some(Box::new(DnsResolverStatus {
                enabled: true,
                fake_ip: true,
                listen: vec!["127.0.0.1:1053".parse().unwrap()],
                policy_count: 12,
                proxy_nameserver: vec![DnsServer {
                    address: "https://resolver.example/dns-query".into(),
                    transport: "DoH".into(),
                }],
                direct_nameserver: vec![DnsServer {
                    address: "tls://192.0.2.53".into(),
                    transport: "DoT".into(),
                }],
                ..Default::default()
            })),
            traffic: Some(Box::new(TrafficTelemetry {
                nodes: Some(
                    [(
                        "12".into(),
                        NodeTraffic {
                            session: 12,
                            hour: 13,
                            day: 14,
                            week: 15,
                            month: 9_007_199_254_740_993,
                            persist: u64::MAX,
                        },
                    )]
                    .into_iter()
                    .collect(),
                ),
                selected_node: Some("12".into()),
                history_error: None,
            })),
            ..Default::default()
        }),
    }
}

#[test]
fn decode_runtime_snapshot_preserves_view_counters_and_rejects_overflow() {
    use astra_model::runtime::RuntimeView;
    let populated = runtime_wire_fixture();
    let mut empty = populated.clone();
    empty
        .telemetry
        .as_mut()
        .unwrap()
        .dns
        .as_mut()
        .unwrap()
        .records
        .clear();
    let legacy = RuntimeView {
        snapshot: populated.snapshot.clone(),
        telemetry: None,
    };
    for view in [&populated, &empty, &legacy] {
        let native = serde_json::to_value(view).unwrap();
        let decoded = decode_runtime_snapshot(v::ResponseBody::Local(native)).unwrap();
        assert_eq!(decoded.pid, 123);
        assert_eq!(decoded.download, u64::MAX);
    }
    let wrapped = serde_json::json!({
        "snapshot": serde_json::to_value(&populated.snapshot).unwrap(),
        "telemetry": null,
    });
    let decoded = decode_runtime_snapshot(v::ResponseBody::Local(wrapped)).unwrap();
    assert_eq!(decoded.connections.len(), 1);
    assert_eq!(decoded.connections[0].upload, 13);

    let mut overflow = serde_json::to_value(&populated.snapshot).unwrap();
    overflow["upload"] = "18446744073709551616".into();
    assert!(
        decode_runtime_snapshot(v::ResponseBody::Local(overflow)).is_err(),
        "invalid counter types must error instead of becoming zero or rounding"
    );
}

#[tokio::test]
#[ignore = "read-only check against ASTRA_RUNTIME_TEST_SOCKET and ASTRA_RUNTIME_TEST_INSTANCE"]
async fn live_runtime_subscription_decodes_dns_metadata() {
    let socket = PathBuf::from(
        std::env::var_os("ASTRA_RUNTIME_TEST_SOCKET").expect("management socket required"),
    );
    let name = std::env::var("ASTRA_RUNTIME_TEST_INSTANCE").expect("instance required");
    let (pid, control_socket, boot_id) = crate::client::core_link::resolve_socket(&socket, &name)
        .await
        .unwrap();
    let first =
        crate::client::core_link::runtime_view(&control_socket, pid, boot_id.as_deref())
            .await
            .unwrap();
    assert!(first.snapshot.pid > 0);
    let meta = first
        .telemetry
        .expect("enhanced runtime telemetry required");
    let records = meta.dns.expect("DNS history required");
    assert!(
        !records.records.is_empty(),
        "generate a DNS query before running this read-only check"
    );
    assert!(meta.dns_resolver.is_some());
    println!("Decoded live DNS sample: {} records", records.records.len());
}

#[test]
fn rows_from_v2_projects_instances_and_details_directly() {
    let snapshot = rows_from_v2(vec![v::Instance {
        id: "uuid-1".into(),
        name: "proxy".into(),
        kind: astra_model::CoreKind::Core,
        config: PathBuf::from("proxy.toml"),
        pid: Some(42),
        state: "Running".into(),
        uptime_secs: "123".into(),
        capabilities: vec!["diagnostics".into()],
        changed: true,
        details: Some(InstanceDetails {
            auto_start: true,
            control_socket: Some(PathBuf::from("core.sock")),
            boot_id: Some("boot-1".into()),
            ..Default::default()
        }),
    }]);
    assert_eq!(snapshot.rows.len(), 1);
    assert_eq!(snapshot.rows[0].instance.name, "proxy");
    assert_eq!(snapshot.rows[0].instance.kind, Kind::Core);
    assert_eq!(snapshot.rows[0].uptime, 123);
    assert!(snapshot.rows[0].changed);
    let details = &snapshot.details.as_ref().unwrap()["proxy"];
    assert!(details.auto_start);
    assert_eq!(
        details.control_socket.as_deref(),
        Some(Path::new("core.sock"))
    );
    assert_eq!(details.boot_id.as_deref(), Some("boot-1"));
}

#[tokio::test]
async fn core_link_monitor_snapshot_returns_stopped_baseline_when_idle() {
    let sample = crate::client::core_link::monitor_snapshot("proxy", Kind::Core, None, None)
        .await
        .unwrap();
    assert_eq!(sample.instance, "proxy");
    assert_eq!(sample.pid, None);
    assert_eq!(sample.uptime_secs, "0");
    assert!(sample.error.is_none());

    let server_sample =
        crate::client::core_link::monitor_snapshot("server", Kind::Server, None, None)
            .await
            .unwrap();
    assert_eq!(server_sample.instance, "server");
    assert_eq!(server_sample.pid, None);
    assert_eq!(server_sample.uptime_secs, "0");
    assert!(server_sample.error.is_none());
}

#[tokio::test]
async fn save_document_executes_save_config_and_returns_save_outcome() {
    let fixture = crate::client::import::tests::Fixture::new();
    let socket = fixture.0.join("save-v2.sock");
    let listener = astra_platform::platform::LocalListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let req: v::Request = astra_ipc::management::client::receive(&mut stream)
            .await
            .unwrap();
        assert!(matches!(
            req.body,
            v::RequestBody::Execute {
                command: v::Command::SaveConfig {
                    ref instance,
                    ref original,
                    ref text,
                },
                ..
            } if instance == "proxy" && original == "orig" && text == "edited"
        ));
        astra_ipc::management::client::send(
            &mut stream,
            &v::Response::success(
                req.id,
                v::ResponseBody::SaveOutcome(v::SaveOutcome {
                    state: v::SaveState::Applied,
                    disk_saved: Some(true),
                    runtime_applied: Some(true),
                    recovery: None,
                    operation_id: "op".into(),
                    message: "Saved directly".into(),
                }),
            ),
        )
        .await
        .unwrap();
    });
    let message = save_document(&socket, "proxy".into(), "orig".into(), "edited".into())
        .await
        .unwrap();
    assert_eq!(message, "Saved directly");
    server.await.unwrap();
}

#[tokio::test]
async fn save_document_surfaces_conflict_api_error_with_save_outcome_details() {
    let fixture = crate::client::import::tests::Fixture::new();
    let socket = fixture.0.join("save-conflict-v2.sock");
    let listener = astra_platform::platform::LocalListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let req: v::Request = astra_ipc::management::client::receive(&mut stream)
            .await
            .unwrap();
        assert!(matches!(
            req.body,
            v::RequestBody::Execute {
                command: v::Command::SaveConfig {
                    ref instance,
                    ref original,
                    ref text,
                },
                ..
            } if instance == "proxy" && original == "orig" && text == "edited"
        ));
        astra_ipc::management::client::send(
            &mut stream,
            &v::Response {
                version: v::VERSION,
                id: req.id,
                result: Err(v::ApiError {
                        code: v::ErrorCode::Conflict,
                        message: "File changed on disk; reopen before editing".into(),
                        details: Some(v::SaveOutcome {
                            state: v::SaveState::Rejected,
                            disk_saved: Some(false),
                            runtime_applied: Some(false),
                            recovery: None,
                            operation_id: "op-conflict".into(),
                            message: "File changed on disk; reopen before editing".into(),
                        }),
                    }),
                },
            )
            .await
            .unwrap();
    });
    let err = save_document(&socket, "proxy".into(), "orig".into(), "edited".into())
        .await
        .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("Conflict"), "{text}");
    assert!(
        text.contains("File changed on disk; reopen before editing"),
        "{text}"
    );
    server.await.unwrap();
}

#[test]
fn save_outcome_handles_next_start_and_failure_fallbacks() {
    let outcome = |state, message: &str| {
        v::ResponseBody::SaveOutcome(v::SaveOutcome {
            state,
            disk_saved: Some(true),
            runtime_applied: None,
            recovery: None,
            operation_id: "op".into(),
            message: message.into(),
        })
    };

    let msg = save_outcome(
        outcome(v::SaveState::NextStart, ""),
        "Save configuration failed",
        "saved outcome",
    )
    .unwrap();
    assert_eq!(
        msg,
        "Validated and saved; configuration applied where supported"
    );

    let err = save_outcome(
        outcome(v::SaveState::Rejected, ""),
        "Save configuration failed",
        "saved outcome",
    )
    .unwrap_err();
    assert_eq!(err.to_string(), "Save configuration failed");

    let err = save_outcome(
        outcome(v::SaveState::Rejected, ""),
        "Save routing configuration failed",
        "saved routing outcome",
    )
    .unwrap_err();
    assert_eq!(err.to_string(), "Save routing configuration failed");

    let err = save_outcome(
        outcome(v::SaveState::RecoveryFailed, "restore failed"),
        "Save configuration failed",
        "saved outcome",
    )
    .unwrap_err();
    assert_eq!(err.to_string(), "restore failed");

    let err = save_outcome(
        v::ResponseBody::Done {
            message: "ok".into(),
        },
        "Save routing configuration failed",
        "saved routing outcome",
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("Expected saved routing outcome"),
        "{err}"
    );
}

#[test]
fn check_hello_rejects_version_or_build_id_mismatch_and_advises_restart() {
    let valid = v::Hello {
        version: v::VERSION,
        role: "agent".into(),
        epoch: "boot-1".into(),
        build_id: env!("CARGO_PKG_VERSION").into(),
    };
    check_hello(&valid).unwrap();

    let mut bad_version = valid.clone();
    bad_version.version = v::VERSION + 1;
    let err = check_hello(&bad_version).unwrap_err();
    assert!(err.to_string().contains("Restart astra-manager"), "{err:#}");

    let mut bad_build = valid;
    bad_build.build_id = "0.0.0-mismatch".into();
    let err = check_hello(&bad_build).unwrap_err();
    assert!(err.to_string().contains("Restart astra-manager"), "{err:#}");
}
