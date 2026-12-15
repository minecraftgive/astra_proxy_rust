use astra_ipc::control::{
    self,
    stream::{self, apply_delta, compute_delta, encode_payload},
    Control,
};
use astra_model::{
    control::{
        topics, Command, Request, StreamCommand, Subscription, TelemetryBaseline, TypedStreamFrame,
        TypedStreamPayload, TYPED_STREAM_VERSION,
    },
    runtime::{Connection, DnsQuery, DnsQueryLog, RuntimeTelemetry, RuntimeView},
};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{sync::watch, time::timeout};

fn temp_socket(tag: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("astra-st-{tag}-{}-{n}.sock", std::process::id()))
}

fn steady_baseline(
    boot_id: &str,
    sample_elapsed_ms: u64,
    conn_count: usize,
    dns_count: usize,
    jitter_ms: u64,
) -> TelemetryBaseline {
    let mut view = RuntimeView::default();
    view.snapshot.pid = std::process::id();
    view.snapshot.upload = 1_000_000;
    view.snapshot.download = 5_000_000;
    view.snapshot.active = conn_count;
    view.snapshot.total = conn_count as u64;
    view.snapshot.connections = (0..conn_count)
        .map(|i| Connection {
            id: i as u64 + 1,
            source: Some("127.0.0.1:50000".into()),
            host: format!("service-{i}.example.org"),
            port: 443,
            network: "tcp".into(),
            inbound: "socks5".into(),
            outbound: "PROXY".into(),
            upload: 1024 * (i as u64 + 1),
            download: 8192 * (i as u64 + 1),
            elapsed_ms: sample_elapsed_ms.saturating_sub(100 + i as u64) + jitter_ms,
            process: None,
        })
        .collect();
    let records = (0..dns_count)
        .map(|i| DnsQuery {
            resolver: "r1".into(),
            id: i as u64 + 1,
            timestamp_ms: 1_700_000_000_000 + i as u64,
            domain: format!("cdn-{i}.example.org"),
            query_type: "A".into(),
            source: "127.0.0.1".into(),
            upstream: Some("udp://1.1.1.1:53".into()),
            status: "ok".into(),
            answers: vec!["93.184.216.34".into()],
            answers_truncated: false,
            duration_us: 1200,
            error: None,
        })
        .collect();
    view.telemetry = Some(RuntimeTelemetry {
        host_boot_id: boot_id.into(),
        active_generation: Some(1),
        sample_sequence: sample_elapsed_ms / 500,
        sample_elapsed_ms,
        dns: Some(Box::new(DnsQueryLog {
            records,
            truncated: false,
        })),
        ..Default::default()
    });
    TelemetryBaseline {
        view,
        sampled_at_ms: sample_elapsed_ms,
        ..Default::default()
    }
}

#[test]
fn typed_delta_is_more_than_10x_smaller_than_full_on_steady_state() {
    let boot = "boot-test";
    let base1 = steady_baseline(boot, 5_000, 128, 256, 0);
    // Advance clock by 500ms with 2ms elapsed_ms jitter (within 5ms tolerance).
    let base2 = steady_baseline(boot, 5_500, 128, 256, 2);

    let full_bytes = bincode::serialized_size(&base2).unwrap();
    let payload = encode_payload(Some(&base1), &base2, false).unwrap();
    let TypedStreamPayload::Delta(delta) = payload else {
        panic!("expected Delta payload for steady-state update");
    };
    let delta_bytes = bincode::serialized_size(&delta).unwrap();
    println!("steady-state (128 conns + 256 dns): full={full_bytes}B delta={delta_bytes}B");
    assert!(
        delta_bytes * 10 < full_bytes,
        "expected delta ({delta_bytes}) * 10 < full ({full_bytes})"
    );
    assert!(
        delta.snapshot.is_none(),
        "idle connections should not produce snapshot delta"
    );

    // Round-trip through bincode and apply delta.
    let wire = bincode::serialize(&delta).unwrap();
    let decoded: astra_model::control::TelemetryDelta = bincode::deserialize(&wire).unwrap();
    let mut reconstructed = base1.clone();
    apply_delta(&mut reconstructed, decoded).unwrap();
    assert_eq!(reconstructed.view.snapshot.connections.len(), 128);
    assert_eq!(
        reconstructed.view.snapshot.connections[0].elapsed_ms,
        base1.view.snapshot.connections[0].elapsed_ms + 500
    );
    assert_eq!(
        reconstructed
            .view
            .telemetry
            .as_ref()
            .unwrap()
            .dns
            .as_ref()
            .unwrap()
            .records
            .len(),
        256
    );

    // Verify generation change triggers Reset.
    let mut gen2 = base2.clone();
    gen2.view.telemetry.as_mut().unwrap().active_generation = Some(2);
    assert!(matches!(
        encode_payload(Some(&base2), &gen2, false).unwrap(),
        TypedStreamPayload::Reset(_)
    ));
}

#[tokio::test]
async fn dynamic_topic_update_without_reconnect() {
    let path = temp_socket("topics");
    let sample_calls = Arc::new(AtomicUsize::new(0));
    let calls = sample_calls.clone();
    let control = Control::bind(Some(path.clone()))
        .unwrap()
        .with_topic_telemetry(move |mask| {
            calls.fetch_add(1, Ordering::Relaxed);
            async move {
                let mut view = RuntimeView::default();
                view.snapshot.pid = std::process::id();
                view.snapshot.upload = mask as u64;
                view.telemetry = Some(RuntimeTelemetry {
                    host_boot_id: astra_platform::lifecycle::boot_id().into(),
                    active_generation: Some(1),
                    dns: Some(Box::new(DnsQueryLog {
                        records: vec![DnsQuery {
                            resolver: "r".into(),
                            id: 1,
                            domain: "example.com".into(),
                            ..Default::default()
                        }],
                        truncated: false,
                    })),
                    ..Default::default()
                });
                Ok(view)
            }
        });
    let server = tokio::spawn(async move { control.shutdown().await.unwrap() });
    let id = control::identity(&path).await.unwrap();
    assert_eq!(
        stream::capabilities(&path, &id).await.unwrap(),
        TYPED_STREAM_VERSION
    );
    assert_eq!(sample_calls.load(Ordering::Relaxed), 0);

    let (spec_tx, spec_rx) = watch::channel(Subscription {
        id: 1,
        interval_ms: 100,
        topics: topics::OVERVIEW,
    });
    let (out_tx, mut out_rx) = watch::channel(None);
    let ep = path.clone();
    let client =
        tokio::spawn(async move { stream::watch_telemetry_stream(&ep, id, spec_rx, out_tx).await });

    timeout(Duration::from_secs(5), out_rx.changed())
        .await
        .unwrap()
        .unwrap();
    {
        let reading = out_rx.borrow().clone().unwrap();
        assert_eq!(reading.topics, topics::OVERVIEW);
        assert!(reading.baseline.view.telemetry.as_ref().unwrap().dns.is_none());
        assert!(reading.baseline.internal.is_none());
    }

    // Dynamically add DNS and MONITOR topics on the same connection.
    spec_tx.send_replace(Subscription {
        id: 2,
        interval_ms: 100,
        topics: topics::DNS | topics::MONITOR,
    });
    timeout(Duration::from_secs(5), async {
        loop {
            out_rx.changed().await.unwrap();
            if let Some(reading) = out_rx.borrow().clone() {
                if reading.topics == (topics::DNS | topics::MONITOR) {
                    assert!(reading.baseline.view.telemetry.as_ref().unwrap().dns.is_some());
                    assert!(reading.baseline.internal.is_some());
                    break;
                }
            }
        }
    })
    .await
    .unwrap();

    drop(spec_tx);
    client.await.unwrap().unwrap();
    control::request(&path, Command::Stop).await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn backpressure_overflow_triggers_reset_and_metric() {
    let path = temp_socket("overflow");
    let seq = Arc::new(AtomicU64::new(0));
    let seq_clone = seq.clone();
    let control = Control::bind(Some(path.clone()))
        .unwrap()
        .with_topic_telemetry(move |_mask| {
            let tick = seq_clone.fetch_add(1, Ordering::Relaxed) + 1;
            async move {
                // Produce a ~256KB changing payload so a paused reader fills the local socket
                // buffer and forces Hub::serve to skip at least one revision.
                let mut view = RuntimeView::default();
                view.snapshot.pid = std::process::id();
                view.snapshot.upload = tick * 1024;
                view.snapshot.connections = (0..1500)
                    .map(|i| Connection {
                        id: i as u64 + 1,
                        source: Some("127.0.0.1:40000".into()),
                        host: format!("overflow-host-{i:04}-payload-padding.example.org"),
                        port: 443,
                        network: "tcp".into(),
                        inbound: "socks5".into(),
                        outbound: "PROXY".into(),
                        upload: tick * 100 + i as u64,
                        download: tick * 200 + i as u64,
                        elapsed_ms: tick * 100,
                        process: None,
                    })
                    .collect();
                view.telemetry = Some(RuntimeTelemetry {
                    host_boot_id: astra_platform::lifecycle::boot_id().into(),
                    active_generation: Some(1),
                    sample_sequence: tick,
                    sample_elapsed_ms: tick * 100,
                    ..Default::default()
                });
                Ok(view)
            }
        });
    let server = tokio::spawn(async move { control.shutdown().await.unwrap() });
    let id = control::identity(&path).await.unwrap();

    let overflow_before = astra_model::observe::snapshot(&id.boot_id)
        .metrics
        .into_iter()
        .find(|m| m.name == "ipc.stream_overflow")
        .map(|m| m.value)
        .unwrap_or(0);

    let mut raw = astra_platform::platform::connect_trusted(&path)
        .await
        .unwrap();
    astra_ipc::send(
        &mut raw,
        &Request {
            api_version: astra_ipc::API_VERSION,
            expected_boot_id: Some(id.boot_id.clone()),
            command: Command::WatchTelemetryStream {
                subscription: Subscription {
                    id: 1,
                    interval_ms: 100,
                    topics: topics::CONNECTIONS,
                },
            },
        },
    )
    .await
    .unwrap();

    // Read the initial Snapshot.
    let first: TypedStreamFrame = timeout(
        Duration::from_secs(5),
        astra_ipc::receive_management(&mut raw),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(first.payload, TypedStreamPayload::Snapshot(_)));

    // Pause reading long enough for the socket send buffer to fill and Hub to overwrite watch.
    tokio::time::sleep(Duration::from_millis(700)).await;

    let mut saw_reset = false;
    for _ in 0..12 {
        let frame: TypedStreamFrame = timeout(
            Duration::from_secs(5),
            astra_ipc::receive_management(&mut raw),
        )
        .await
        .unwrap()
        .unwrap();
        if matches!(frame.payload, TypedStreamPayload::Reset(_)) {
            saw_reset = true;
            break;
        }
    }
    assert!(saw_reset, "expected Reset frame after backpressure overflow");

    let overflow_after = astra_model::observe::snapshot(&id.boot_id)
        .metrics
        .into_iter()
        .find(|m| m.name == "ipc.stream_overflow")
        .map(|m| m.value)
        .unwrap_or(0);
    assert!(
        overflow_after > overflow_before,
        "expected ipc.stream_overflow to increment ({overflow_before} -> {overflow_after})"
    );

    drop(raw);
    control::request(&path, Command::Stop).await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn sequence_gap_sends_resync_ignores_deltas_until_reset_and_rejects_wrong_boot() {
    let path = temp_socket("gap");
    let listener = astra_platform::platform::bind_listener(&path).unwrap();
    let id = astra_platform::lifecycle::identity(None).unwrap();
    let boot = id.boot_id.clone();

    let (_spec_tx, spec_rx) = watch::channel(Subscription {
        id: 1,
        interval_ms: 500,
        topics: topics::OVERVIEW,
    });
    let (out_tx, mut out_rx) = watch::channel(None);
    let ep = path.clone();
    let client =
        tokio::spawn(async move { stream::watch_telemetry_stream(&ep, id, spec_rx, out_tx).await });

    let (mut s, _) = listener.accept().await.unwrap();
    let req: Request = astra_ipc::receive(&mut s).await.unwrap();
    assert_eq!(req.expected_boot_id.as_deref(), Some(boot.as_str()));

    let mut base = steady_baseline(&boot, 1000, 1, 0, 0);
    base.view.snapshot.upload = 10;
    let mut frame = TypedStreamFrame {
        version: TYPED_STREAM_VERSION,
        boot_id: boot.clone(),
        subscription: 1,
        sequence: 1,
        elapsed_ms: 10,
        payload: TypedStreamPayload::Snapshot(Box::new(base.clone())),
    };
    astra_ipc::send_management(&mut s, &frame).await.unwrap();
    timeout(Duration::from_secs(3), out_rx.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        out_rx.borrow().as_ref().unwrap().baseline.view.snapshot.upload,
        10
    );

    // Inject sequence gap (1 -> 3). Client must send Resync.
    let mut next_base = base.clone();
    next_base.view.snapshot.upload = 55;
    let delta = compute_delta(&base, &next_base);
    frame.sequence = 3;
    frame.payload = TypedStreamPayload::Delta(Box::new(delta.clone()));
    astra_ipc::send_management(&mut s, &frame).await.unwrap();

    let cmd: StreamCommand = timeout(Duration::from_secs(3), astra_ipc::receive_management(&mut s))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cmd, StreamCommand::Resync);

    // Send another Delta before Reset — client must ignore it.
    frame.sequence = 4;
    frame.payload = TypedStreamPayload::Delta(Box::new(delta));
    astra_ipc::send_management(&mut s, &frame).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        out_rx.borrow().as_ref().unwrap().baseline.view.snapshot.upload,
        10
    );

    // Now send Reset with upload = 99 — client must apply it.
    next_base.view.snapshot.upload = 99;
    frame.sequence = 5;
    frame.payload = TypedStreamPayload::Reset(Box::new(next_base));
    astra_ipc::send_management(&mut s, &frame).await.unwrap();
    timeout(Duration::from_secs(3), out_rx.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        out_rx.borrow().as_ref().unwrap().baseline.view.snapshot.upload,
        99
    );

    // Send frame with wrong boot_id — client must fail with InvalidData.
    frame.sequence = 6;
    frame.boot_id = "wrong-boot-id".into();
    astra_ipc::send_management(&mut s, &frame).await.unwrap();
    let err = client.await.unwrap().unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[tokio::test]
async fn server_rejects_wrong_boot_id_on_stream_and_capabilities() {
    let path = temp_socket("wrong-boot");
    let control = Control::bind(Some(path.clone()))
        .unwrap()
        .with_topic_telemetry(|_| async { Ok(RuntimeView::default()) });
    let server = tokio::spawn(async move { control.shutdown().await.unwrap() });

    let mut wrong_id = control::identity(&path).await.unwrap();
    wrong_id.boot_id = "stale-boot-id".into();

    // Server closes connection when expected_boot_id does not match.
    let mut raw = astra_platform::platform::connect_trusted(&path)
        .await
        .unwrap();
    astra_ipc::send(
        &mut raw,
        &Request {
            api_version: astra_ipc::API_VERSION,
            expected_boot_id: Some(wrong_id.boot_id.clone()),
            command: Command::WatchTelemetryStream {
                subscription: Subscription {
                    id: 1,
                    interval_ms: 500,
                    topics: topics::OVERVIEW,
                },
            },
        },
    )
    .await
    .unwrap();
    let res: std::io::Result<TypedStreamFrame> =
        timeout(Duration::from_secs(3), astra_ipc::receive_management(&mut raw))
            .await
            .unwrap();
    assert!(res.is_err(), "server must reject wrong boot_id");

    // Capabilities returns 0 (EOF) when expected_boot_id mismatches.
    assert_eq!(stream::capabilities(&path, &wrong_id).await.unwrap(), 0);

    control::request(&path, Command::Stop).await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn stream_resource_isolation_preserves_control_plane() {
    let path = temp_socket("isolation");
    let control = Control::bind(Some(path.clone()))
        .unwrap()
        .with_topic_telemetry(|_| async {
            let mut view = RuntimeView::default();
            view.snapshot.pid = std::process::id();
            view.telemetry = Some(RuntimeTelemetry {
                host_boot_id: astra_platform::lifecycle::boot_id().into(),
                active_generation: Some(1),
                ..Default::default()
            });
            Ok(view)
        });
    let server = tokio::spawn(async move { control.shutdown().await.unwrap() });
    let id = control::identity(&path).await.unwrap();

    // Fill all 16 dedicated stream_permits.
    let mut held = Vec::new();
    for i in 0..16u64 {
        let mut s = astra_platform::platform::connect_trusted(&path)
            .await
            .unwrap();
        astra_ipc::send(
            &mut s,
            &Request {
                api_version: astra_ipc::API_VERSION,
                expected_boot_id: Some(id.boot_id.clone()),
                command: Command::WatchTelemetryStream {
                    subscription: Subscription {
                        id: i + 1,
                        interval_ms: 500,
                        topics: topics::OVERVIEW,
                    },
                },
            },
        )
        .await
        .unwrap();
        let frame: TypedStreamFrame = timeout(
            Duration::from_secs(5),
            astra_ipc::receive_management(&mut s),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(matches!(frame.payload, TypedStreamPayload::Snapshot(_)));
        held.push(s);
    }

    // 17th stream must fail immediately with an Error frame.
    let mut extra = astra_platform::platform::connect_trusted(&path)
        .await
        .unwrap();
    astra_ipc::send(
        &mut extra,
        &Request {
            api_version: astra_ipc::API_VERSION,
            expected_boot_id: Some(id.boot_id.clone()),
            command: Command::WatchTelemetryStream {
                subscription: Subscription {
                    id: 17,
                    interval_ms: 500,
                    topics: topics::OVERVIEW,
                },
            },
        },
    )
    .await
    .unwrap();
    let frame: TypedStreamFrame = timeout(
        Duration::from_secs(3),
        astra_ipc::receive_management(&mut extra),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        matches!(frame.payload, TypedStreamPayload::Error(ref msg) if msg.contains("limit")),
        "expected limit error frame, got {frame:?}"
    );

    // Control plane Status requests must still succeed immediately.
    let status = timeout(
        Duration::from_secs(2),
        control::request(&path, Command::Status),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(status.pid, std::process::id());

    drop(held);
    drop(extra);
    control::request(&path, Command::Stop).await.unwrap();
    server.await.unwrap();
}
