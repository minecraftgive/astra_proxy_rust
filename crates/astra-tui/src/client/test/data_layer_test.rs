use super::*;
use astra_model::{
    control::{
        Command, Request, StreamCommand, TelemetryBaseline, TypedStreamFrame, TypedStreamPayload,
        TYPED_STREAM_VERSION,
    },
    runtime::{
        Connection, ProcessMetrics, RuntimeTelemetry, RuntimeView, Snapshot, TelemetryFrame,
    },
};
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn data_demand_for_view_exact_masks_and_cadences() {
    let home = DataDemand::for_view(
        navigation::HOME,
        ActivitySubview::Connections,
        false,
        1000,
        false,
    );
    assert!(home.instances);
    assert_eq!(
        home.telemetry_topics,
        topics::OVERVIEW | topics::GROUPS | topics::CONNECTIONS | topics::PROCESS
    );
    assert_eq!(home.telemetry_interval_ms, 1000);
    assert!(!home.paused);

    let home_mon = DataDemand::for_view(
        navigation::HOME,
        ActivitySubview::Connections,
        true,
        1000,
        false,
    );
    assert_eq!(
        home_mon.telemetry_topics,
        topics::OVERVIEW | topics::GROUPS | topics::CONNECTIONS | topics::PROCESS | topics::MONITOR
    );
    assert_eq!(home_mon.telemetry_interval_ms, 1000);

    let proxies = DataDemand::for_view(
        navigation::PROXIES,
        ActivitySubview::Connections,
        false,
        1000,
        false,
    );
    assert_eq!(proxies.telemetry_topics, topics::GROUPS | topics::OVERVIEW);
    assert_eq!(proxies.telemetry_interval_ms, 1000);

    let act_conn = DataDemand::for_view(
        navigation::CONNECTIONS,
        ActivitySubview::Connections,
        false,
        2000,
        false,
    );
    assert_eq!(
        act_conn.telemetry_topics,
        topics::CONNECTIONS | topics::OVERVIEW | topics::PROCESS
    );
    assert_eq!(act_conn.telemetry_interval_ms, 1000);

    // Minimum floor of 500ms for Connections & DNS.
    let act_conn_fast = DataDemand::for_view(
        navigation::CONNECTIONS,
        ActivitySubview::Connections,
        false,
        500,
        false,
    );
    assert_eq!(act_conn_fast.telemetry_interval_ms, 500);

    let act_dns = DataDemand::for_view(
        navigation::DNS,
        ActivitySubview::Dns,
        false,
        1600,
        true,
    );
    assert_eq!(act_dns.telemetry_topics, topics::DNS | topics::OVERVIEW);
    assert_eq!(act_dns.telemetry_interval_ms, 800);
    assert!(act_dns.paused);

    let act_logs = DataDemand::for_view(
        navigation::LOGS,
        ActivitySubview::Logs,
        false,
        500,
        false,
    );
    assert_eq!(act_logs.telemetry_topics, topics::OVERVIEW);
    assert_eq!(act_logs.telemetry_interval_ms, 2000);

    for page in [
        navigation::RULES,
        navigation::DOCTOR,
        navigation::PROFILES,
        navigation::SETTINGS,
    ] {
        let d = DataDemand::for_view(page, ActivitySubview::Connections, false, 500, false);
        assert_eq!(d.telemetry_topics, topics::OVERVIEW);
        assert_eq!(d.telemetry_interval_ms, 2000);
    }

    let bg = DataDemand::background();
    assert_eq!(
        bg,
        DataDemand {
            instances: true,
            telemetry_topics: topics::OVERVIEW,
            telemetry_interval_ms: 5000,
            paused: false,
        }
    );
}

fn make_baseline(pid: u32, boot_id: &str, upload: u64, conn_count: usize) -> TelemetryBaseline {
    let connections = (0..conn_count)
        .map(|i| Connection {
            id: (i + 1) as u64,
            source: None,
            host: format!("host-{i}.example"),
            port: 443,
            network: "tcp".into(),
            inbound: "socks5".into(),
            outbound: "DIRECT".into(),
            upload: 0,
            download: 0,
            elapsed_ms: 100,
            process: None,
        })
        .collect();
    TelemetryBaseline {
        view: RuntimeView {
            snapshot: Snapshot {
                pid,
                upload,
                connections,
                ..Default::default()
            },
            telemetry: Some(RuntimeTelemetry {
                host_boot_id: boot_id.into(),
                sample_sequence: upload,
                sample_elapsed_ms: upload * 100,
                coverage: astra_model::runtime::Coverage::Complete,
                ..Default::default()
            }),
        },
        process: ProcessMetrics::default(),
        upload_bps: upload,
        download_bps: upload * 2,
        sampled_at_ms: 1000 + upload,
        applied: None,
        internal: None,
    }
}

#[tokio::test]
async fn dynamic_set_demand_updates_typed_stream_without_reconnect() {
    let fixture = crate::client::import::tests::Fixture::new();
    let control_socket = fixture.0.join("typed-core.sock");
    let listener = astra_platform::platform::LocalListener::bind(&control_socket).unwrap();
    let pid = std::process::id();
    let boot_id = "boot-typed-1".to_owned();
    let stream_connects = Arc::new(AtomicUsize::new(0));
    let stream_connects_srv = stream_connects.clone();
    let boot_srv = boot_id.clone();

    let server = tokio::spawn(async move {
        // 1. Capabilities probe -> returns TYPED_STREAM_VERSION (2)
        let (mut s, _) = listener.accept().await.unwrap();
        let req: Request = astra_ipc::receive(&mut s).await.unwrap();
        assert!(matches!(req.command, Command::Capabilities));
        astra_ipc::send(&mut s, &TYPED_STREAM_VERSION).await.unwrap();

        // 2. Single persistent WatchTelemetryStream connection
        let (mut s, _) = listener.accept().await.unwrap();
        stream_connects_srv.fetch_add(1, Ordering::SeqCst);
        let req: Request = astra_ipc::receive(&mut s).await.unwrap();
        let Command::WatchTelemetryStream { subscription: initial_sub } = req.command else {
            panic!("expected WatchTelemetryStream, got {:?}", req.command);
        };
        assert_eq!(initial_sub.topics, topics::OVERVIEW);

        // Send initial snapshot for subscription #1
        let frame1 = TypedStreamFrame {
            version: TYPED_STREAM_VERSION,
            boot_id: boot_srv.clone(),
            subscription: initial_sub.id,
            sequence: 1,
            elapsed_ms: 100,
            payload: TypedStreamPayload::Snapshot(Box::new(make_baseline(pid, &boot_srv, 10, 0))),
        };
        astra_ipc::send_management(&mut s, &frame1).await.unwrap();

        // Expect in-place StreamCommand::UpdateSubscription on the SAME connection
        let cmd: StreamCommand = astra_ipc::receive_management(&mut s).await.unwrap();
        let StreamCommand::UpdateSubscription(updated_sub) = cmd else {
            panic!("expected UpdateSubscription, got {cmd:?}");
        };
        assert_eq!(
            updated_sub.topics,
            topics::CONNECTIONS | topics::OVERVIEW | topics::PROCESS
        );
        assert_ne!(updated_sub.id, initial_sub.id);

        // Send Reset for the updated subscription with connections populated
        let frame2 = TypedStreamFrame {
            version: TYPED_STREAM_VERSION,
            boot_id: boot_srv.clone(),
            subscription: updated_sub.id,
            sequence: 2,
            elapsed_ms: 200,
            payload: TypedStreamPayload::Reset(Box::new(make_baseline(pid, &boot_srv, 42, 2))),
        };
        astra_ipc::send_management(&mut s, &frame2).await.unwrap();

        // Keep connection open briefly until client drops
        let _ = astra_ipc::receive_management::<StreamCommand>(&mut s).await;
    });

    let notify = Arc::new(Notify::new());
    let mut sub = TelemetrySub::spawn(
        fixture.0.join("mgmt.sock"),
        Some(control_socket),
        pid,
        Some(boot_id),
        topics::OVERVIEW,
        1000,
        notify.clone(),
    );

    // Wait for first baseline
    let first = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(Ok(b)) = sub.take() {
                break b;
            }
            notify.notified().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(first.view.snapshot.upload, 10);
    assert_eq!(first.view.snapshot.connections.len(), 0);

    // Update demand in-place without reconnecting
    sub.update_subscription(topics::CONNECTIONS | topics::OVERVIEW | topics::PROCESS, 500);

    let second = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(Ok(b)) = sub.take() {
                if b.view.snapshot.upload == 42 {
                    break b;
                }
            }
            notify.notified().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(second.view.snapshot.connections.len(), 2);
    assert_eq!(stream_connects.load(Ordering::SeqCst), 1);

    drop(sub);
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn transparent_fallback_when_core_capabilities_zero() {
    let fixture = crate::client::import::tests::Fixture::new();
    let control_socket = fixture.0.join("legacy-core.sock");
    let listener = astra_platform::platform::LocalListener::bind(&control_socket).unwrap();
    let pid = std::process::id();
    let boot_id = "boot-legacy-1".to_owned();
    let boot_srv = boot_id.clone();

    let server = tokio::spawn(async move {
        // 1. Capabilities probe -> returns 0 (older Core)
        let (mut s, _) = listener.accept().await.unwrap();
        let req: Request = astra_ipc::receive(&mut s).await.unwrap();
        assert!(matches!(req.command, Command::Capabilities));
        astra_ipc::send(&mut s, &0u16).await.unwrap();

        // 2. Falls back to legacy Command::WatchTelemetry
        let (mut s, _) = listener.accept().await.unwrap();
        let req: Request = astra_ipc::receive(&mut s).await.unwrap();
        assert!(matches!(req.command, Command::WatchTelemetry { .. }));

        let frame = TelemetryFrame {
            view: RuntimeView {
                snapshot: Snapshot {
                    pid,
                    upload: 777,
                    ..Default::default()
                },
                telemetry: Some(RuntimeTelemetry {
                    host_boot_id: boot_srv,
                    sample_sequence: 1,
                    sample_elapsed_ms: 500,
                    coverage: astra_model::runtime::Coverage::Complete,
                    ..Default::default()
                }),
            },
            process: ProcessMetrics::default(),
            upload_bps: 77,
            download_bps: 88,
            sampled_at_ms: 5555,
        };
        let resp: std::result::Result<TelemetryFrame, String> = Ok(frame);
        astra_ipc::send_management(&mut s, &resp).await.unwrap();

        tokio::time::sleep(Duration::from_millis(200)).await;
    });

    let notify = Arc::new(Notify::new());
    let mut sub = TelemetrySub::spawn(
        fixture.0.join("mgmt.sock"),
        Some(control_socket),
        pid,
        Some(boot_id),
        topics::OVERVIEW,
        500,
        notify.clone(),
    );

    let baseline = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(Ok(b)) = sub.take() {
                break b;
            }
            notify.notified().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(baseline.view.snapshot.upload, 777);
    assert_eq!(baseline.upload_bps, 77);
    assert_eq!(baseline.download_bps, 88);

    drop(sub);
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn pause_freezes_emitted_updates_and_unpause_delivers_latest_baseline() {
    let (_list_tx, list_rx) = watch::channel(None);
    let (rt_tx, rt_rx) = watch::channel(None);
    let notify = Arc::new(Notify::new());
    let list_feed = Feed::from_test_receiver(list_rx);

    let mut layer = DataLayer::for_test(list_feed, rt_rx, ("proxy".into(), 42), notify.clone());
    let mut ui = Client::new();
    ui.update_rows(RowsSnapshot {
        rows: vec![Row {
            instance: Instance {
                name: "proxy".into(),
                config: PathBuf::from("proxy.toml"),
            },
            pid: Some(42),
            state: "Running".into(),
            uptime: 1,
            changed: false,
        }],
        details: None,
    });
    ui.active_profile = Some("proxy".into());

    tokio::task::LocalSet::new()
        .run_until(async move {
            // Unpaused: baseline #1 is delivered immediately.
            rt_tx.send_replace(Some(Ok(make_baseline(42, "boot-p", 100, 1))));
            let u1 = layer.poll(&mut ui).await;
            assert!(u1.runtime_updated);
            assert_eq!(ui.runtime.snapshot.as_ref().unwrap().upload, 100);
            assert_eq!(layer.latest_telemetry().unwrap().view.snapshot.upload, 100);

            // Pause: baseline #2 and #3 update internal latest_telemetry, but UI stays frozen at 100.
            let mut paused_demand = layer.demand();
            paused_demand.paused = true;
            layer.set_demand(paused_demand);

            rt_tx.send_replace(Some(Ok(make_baseline(42, "boot-p", 200, 2))));
            let u2 = layer.poll(&mut ui).await;
            assert!(!u2.runtime_updated);
            assert_eq!(ui.runtime.snapshot.as_ref().unwrap().upload, 100);
            assert_eq!(layer.latest_telemetry().unwrap().view.snapshot.upload, 200);

            rt_tx.send_replace(Some(Ok(make_baseline(42, "boot-p", 300, 3))));
            let u3 = layer.poll(&mut ui).await;
            assert!(!u3.runtime_updated);
            assert_eq!(ui.runtime.snapshot.as_ref().unwrap().upload, 100);
            assert_eq!(layer.latest_telemetry().unwrap().view.snapshot.upload, 300);

            // Unpause: next poll immediately delivers latest baseline (300) without waiting for a new frame!
            let mut unpaused_demand = layer.demand();
            unpaused_demand.paused = false;
            layer.set_demand(unpaused_demand);

            let u4 = layer.poll(&mut ui).await;
            assert!(u4.runtime_updated);
            assert_eq!(ui.runtime.snapshot.as_ref().unwrap().upload, 300);
            assert_eq!(ui.runtime.snapshot.as_ref().unwrap().connections.len(), 3);
        })
        .await;
}

#[tokio::test]
async fn manager_events_cursor_replay_and_resync_required_refresh_instances() {
    let fixture = crate::client::import::tests::Fixture::new();
    let socket = fixture.0.join("mgmt-resync.sock");
    let listener = astra_platform::platform::LocalListener::bind(&socket).unwrap();

    let server = tokio::spawn(async move {
        let make_inst = |state: &str| {
            vec![v2::Instance {
                id: "1".into(),
                name: "proxy".into(),
                config: PathBuf::from("proxy.toml"),
                pid: None,
                state: state.into(),
                uptime_secs: 0,
                capabilities: vec![],
                changed: false,
                details: None,
            }]
        };

        // 1. Initial Query::Instances -> "Stopped"
        let (mut s, _) = listener.accept().await.unwrap();
        let req: v2::Request = astra_ipc::management::client::receive(&mut s).await.unwrap();
        assert!(matches!(
            req.body,
            v2::RequestBody::Query(v2::Query::Instances)
        ));
        let resp = v2::Response::success(req.id, v2::ResponseBody::Instances(make_inst("Stopped")));
        astra_ipc::management::client::send(&mut s, &resp)
            .await
            .unwrap();

        // 2. Query::Events -> resync_required = true with cursor = 5
        let (mut s, _) = listener.accept().await.unwrap();
        let req: v2::Request = astra_ipc::management::client::receive(&mut s).await.unwrap();
        assert!(matches!(
            req.body,
            v2::RequestBody::Query(v2::Query::Events { cursor: 0, .. })
        ));
        let resp = v2::Response::success(
            req.id,
            v2::ResponseBody::Events(v2::EventBatch {
                cursor: 5,
                events: vec![],
                resync_required: true,
            }),
        );
        astra_ipc::management::client::send(&mut s, &resp)
            .await
            .unwrap();

        // 3. Resync triggers fresh Query::Instances -> "Running"
        let (mut s, _) = listener.accept().await.unwrap();
        let req: v2::Request = astra_ipc::management::client::receive(&mut s).await.unwrap();
        assert!(matches!(
            req.body,
            v2::RequestBody::Query(v2::Query::Instances)
        ));
        let resp = v2::Response::success(req.id, v2::ResponseBody::Instances(make_inst("Running")));
        astra_ipc::management::client::send(&mut s, &resp)
            .await
            .unwrap();

        // 4. Subsequent Query::Events carries cursor == 5
        let (mut s, _) = listener.accept().await.unwrap();
        let req: v2::Request = astra_ipc::management::client::receive(&mut s).await.unwrap();
        assert!(matches!(
            req.body,
            v2::RequestBody::Query(v2::Query::Events { cursor: 5, .. })
        ));
        tokio::time::sleep(Duration::from_millis(100)).await;
    });

    let notify = Arc::new(Notify::new());
    let mut layer = DataLayer::new(&socket, notify.clone());
    let mut ui = Client::new();

    tokio::task::LocalSet::new()
        .run_until(async move {
            // Wait until resynced state "Running" arrives via DataLayer::poll
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    layer.poll(&mut ui).await;
                    if layer
                        .latest_instances()
                        .and_then(|s| s.rows.first())
                        .is_some_and(|r| r.state == "Running")
                    {
                        break;
                    }
                    notify.notified().await;
                }
            })
            .await
            .unwrap();

            assert_eq!(ui.rows[0].state, "Running");
        })
        .await;

    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}
