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
fn runtime_v2_roundtrip_preserves_dns_and_traffic_counters_and_numeric_text() {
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
    for view in [populated, empty, legacy] {
        let native = serde_json::to_value(&view).unwrap();
        let decoded = decode_runtime_view(v::ResponseBody::Runtime(v::RuntimeSnapshot::Client(
            native.clone(),
        )))
        .unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), native);
    }
    let mut overflow = serde_json::to_value(runtime_wire_fixture()).unwrap();
    overflow["telemetry"]["dns"]["records"][0]["duration_us"] = "18446744073709551616".into();
    assert!(
        decode_runtime_view(v::ResponseBody::Runtime(v::RuntimeSnapshot::Client(
            overflow
        )))
        .is_err(),
        "invalid counter types must error instead of becoming zero or rounding"
    );
}

#[tokio::test]
async fn runtime_feed_decodes_v2_dns_records_directly() {
    let fixture = crate::client::import::tests::Fixture::new();
    let socket = fixture.0.join("runtime-v2.sock");
    let listener = astra_platform::platform::LocalListener::bind(&socket).unwrap();
    let expected = serde_json::to_value(runtime_wire_fixture()).unwrap();
    let payload = expected.clone();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request: v::Request = astra_ipc::management::client::receive(&mut stream)
            .await
            .unwrap();
        assert!(
            matches!(request.body, v::RequestBody::Query(v::Query::Runtime { instance }) if instance == "dns-profile")
        );
        astra_ipc::management::client::send(
            &mut stream,
            &v::Response::success(
                request.id,
                v::ResponseBody::Runtime(v::RuntimeSnapshot::Client(payload)),
            ),
        )
        .await
        .unwrap();
    });
    let mut feed = crate::client::feeds::Feed::runtime(
        socket.clone(),
        "dns-profile".into(),
        500,
        Default::default(),
    );
    let view = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(result) = feed.take() {
                break result.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(serde_json::to_value(view).unwrap(), expected);
    drop(feed);
    server.await.unwrap();
}

#[tokio::test]
#[ignore = "read-only check against ASTRA_RUNTIME_TEST_SOCKET and ASTRA_RUNTIME_TEST_INSTANCE"]
async fn live_runtime_subscription_decodes_dns_metadata() {
    let socket = PathBuf::from(
        std::env::var_os("ASTRA_RUNTIME_TEST_SOCKET").expect("management socket required"),
    );
    let name = std::env::var("ASTRA_RUNTIME_TEST_INSTANCE").expect("instance required");
    let first = decode_runtime_view(
        query(
            &socket,
            v::Query::Runtime {
                instance: name.clone(),
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(first.snapshot.pid > 0);
    let mut feed = crate::client::feeds::Feed::runtime(socket, name, 500, Default::default());
    for _ in 0..2 {
        let view = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(result) = feed.take() {
                    break result.unwrap();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let meta = view.telemetry.expect("enhanced runtime telemetry required");
        let records = meta.dns.expect("DNS history required");
        assert!(
            !records.records.is_empty(),
            "generate a DNS query before running this read-only check"
        );
        assert!(meta.dns_resolver.is_some());
        println!("Decoded live DNS sample: {} records", records.records.len());
    }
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
            ..Default::default()
        }),
    }]);
    assert_eq!(snapshot.rows.len(), 1);
    assert_eq!(snapshot.rows[0].instance.name, "proxy");
    assert_eq!(snapshot.rows[0].instance.kind, Kind::Core);
    assert_eq!(snapshot.rows[0].uptime, 123);
    assert!(snapshot.rows[0].changed);
    assert!(snapshot.details.as_ref().unwrap()["proxy"].auto_start);
}

#[tokio::test]
async fn monitor_maps_durable_v2_identity_to_the_tui_request_name() {
    let fixture = crate::client::import::tests::Fixture::new();
    let socket = fixture.0.join("monitor-v2.sock");
    let listener = astra_platform::platform::LocalListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request: v::Request = astra_ipc::management::client::receive(&mut stream)
            .await
            .unwrap();
        assert!(
            matches!(request.body, v::RequestBody::Query(v::Query::Monitor { instance }) if instance == "proxy")
        );
        let snapshot = v::MonitorSnapshot {
            instance: "cf85e3bf-f8e4-4090-b8c3-69193a0e1ff6".into(),
            pid: Some(42),
            memory_bytes: Some("9007199254740993".into()),
            ..Default::default()
        };
        astra_ipc::management::client::send(
            &mut stream,
            &v::Response::success(request.id, v::ResponseBody::Monitor(snapshot)),
        )
        .await
        .unwrap();
    });
    let sample = monitor(&socket, "proxy".into()).await.unwrap();
    assert_eq!(sample.instance, "proxy");
    assert_eq!(sample.pid, Some(42));
    assert_eq!(sample.memory_bytes.as_deref(), Some("9007199254740993"));
    server.await.unwrap();
}

#[tokio::test]
async fn save_document_executes_save_config_and_returns_save_outcome() {
    let fixture = crate::client::import::tests::Fixture::new();
    let socket = fixture.0.join("save-v2.sock");
    let listener = astra_platform::platform::LocalListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let req: v::Request = astra_ipc::management::client::receive(&mut stream)
                .await
                .unwrap();
            if matches!(req.body, v::RequestBody::Query(v::Query::Events { .. })) {
                astra_ipc::management::client::send(
                    &mut stream,
                    &v::Response::success(
                        req.id,
                        v::ResponseBody::Events(v::EventBatch {
                            events: vec![],
                            cursor: "0".into(),
                            resync_required: false,
                        }),
                    ),
                )
                .await
                .unwrap();
                continue;
            }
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
            break;
        }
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
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let req: v::Request = astra_ipc::management::client::receive(&mut stream)
                .await
                .unwrap();
            if matches!(req.body, v::RequestBody::Query(v::Query::Events { .. })) {
                astra_ipc::management::client::send(
                    &mut stream,
                    &v::Response::success(
                        req.id,
                        v::ResponseBody::Events(v::EventBatch {
                            events: vec![],
                            cursor: "0".into(),
                            resync_required: false,
                        }),
                    ),
                )
                .await
                .unwrap();
                continue;
            }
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
            break;
        }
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
