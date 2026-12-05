use super::*;

#[tokio::test]
async fn telemetry_requires_handler_and_rejects_changed_boot() {
    let path = std::env::temp_dir().join(format!("art-{}.sock", std::process::id()));
    let control = Control::bind(Some(path.clone())).unwrap();
    let task = tokio::spawn(async move { control.shutdown().await.unwrap() });
    assert!(runtime_telemetry(&path)
        .await
        .unwrap_err()
        .to_string()
        .contains("not supported"));
    request(&path, Command::Stop).await.unwrap();
    task.await.unwrap();
    let called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = called.clone();
    let control = Control::bind(Some(path.clone()))
        .unwrap()
        .with_runtime_telemetry(move || {
            observed.store(true, std::sync::atomic::Ordering::Relaxed);
            async { Err("sample failed".into()) }
        });
    let task = tokio::spawn(async move { control.shutdown().await.unwrap() });
    let reply = rpc(
        &path,
        Command::RuntimeTelemetry {
            expected_boot_id: "previous-boot".into(),
        },
        3,
    )
    .await
    .unwrap();
    assert!(
        matches!(reply, Response::RuntimeTelemetry(Err(error)) if error.contains("boot changed"))
    );
    assert!(!called.load(std::sync::atomic::Ordering::Relaxed));
    assert!(runtime_telemetry(&path)
        .await
        .unwrap_err()
        .to_string()
        .contains("sample failed"));
    assert!(called.load(std::sync::atomic::Ordering::Relaxed));
    request(&path, Command::Stop).await.unwrap();
    task.await.unwrap();
}
#[test]
fn publisher_panic_cannot_poison_applied_snapshots() {
    let state = std::sync::Arc::new(arc_swap::ArcSwapOption::empty());
    let publisher = state.clone();
    assert!(std::thread::spawn(move || {
        publish_applied(
            &publisher,
            std::path::Path::new("first.toml"),
            "first",
            &[],
            None,
        );
        panic!("injected publisher failure");
    })
    .join()
    .is_err());
    let retained = state.load_full().unwrap();
    assert_eq!(retained.path, PathBuf::from("first.toml"));
    assert_eq!(retained.digest, combined_config_digest("first", None));
    publish_applied(
        &state,
        std::path::Path::new("next.toml"),
        "next",
        &[],
        Some("default_action = 'direct'"),
    );
    let next = state.load_full().unwrap();
    assert_eq!(next.path, PathBuf::from("next.toml"));
    assert_eq!(
        next.digest,
        combined_config_digest("next", Some("default_action = 'direct'"))
    );
    assert_eq!(retained.digest, combined_config_digest("first", None));
}
#[test]
fn combined_config_digest_tracks_core_and_routing_separately() {
    assert_eq!(
        combined_config_digest("core", None),
        combined_config_digest("core", Some(""))
    );
    assert_ne!(
        combined_config_digest("core", Some("a")),
        combined_config_digest("core", Some("b"))
    );
    assert_ne!(
        combined_config_digest("a", Some("b")),
        combined_config_digest("ab", None)
    );
    applied_with_routing(
        std::path::Path::new("profile.toml"),
        "core",
        Some("default_action = 'direct'"),
    );
    let snapshot = applied_snapshot().unwrap();
    assert_eq!(snapshot.path, PathBuf::from("profile.toml"));
    assert_eq!(
        snapshot.digest,
        combined_config_digest("core", Some("default_action = 'direct'"))
    );
    let node_files = [ConfigFileSnapshot {
        path: PathBuf::from("profile.nodes.toml"),
        text: "[[outbounds]]\ntag = 'a'\n".into(),
    }];
    assert_ne!(
        bundle_config_digest("core", &node_files, Some("default_action = 'direct'")),
        combined_config_digest("core", Some("default_action = 'direct'"))
    );
    applied_bundle(
        std::path::Path::new("profile.toml"),
        "core",
        &node_files,
        Some("default_action = 'direct'"),
    );
    assert_eq!(
        applied_snapshot().unwrap().digest,
        bundle_config_digest("core", &node_files, Some("default_action = 'direct'"))
    );
}
#[test]
fn poisoned_peer_cache_is_reset_before_reuse() {
    let pool = std::sync::Arc::new(std::sync::Mutex::new(ControlPeers::new()));
    let writer = pool.clone();
    assert!(std::thread::spawn(move || {
        let _guard = writer.lock().unwrap();
        panic!("injected cache writer failure");
    })
    .join()
    .is_err());
    assert!(peer_pool(&pool).is_empty());
    assert!(!pool.is_poisoned());
    assert!(peer_pool(&pool).is_empty());
}
#[tokio::test]
async fn monitor_reads_internal_counters_without_changing_status() {
    let path = std::env::temp_dir().join(format!("astra-monitor-test-{}.sock", std::process::id()));
    let control = Control::bind(Some(path.clone())).unwrap();
    let task = tokio::spawn(async move {
        control.shutdown().await.unwrap();
    });
    astra_model::observe::counter!("test.monitor_requests", "测试请求").add(1);
    let snapshot = monitor(&path).await.unwrap();
    assert_eq!(snapshot.epoch, astra_platform::lifecycle::boot_id());
    assert!(snapshot
        .metrics
        .iter()
        .any(|m| m.name == "test.monitor_requests" && m.value == 1));
    assert!(snapshot
        .metrics
        .iter()
        .any(|m| m.name == "runtime.control_queue"));
    assert_eq!(
        request(&path, Command::Status).await.unwrap().pid,
        std::process::id()
    );
    request(&path, Command::Stop).await.unwrap();
    task.await.unwrap();
}
#[tokio::test]
async fn snapshot_uses_bounded_management_frames_without_changing_status_replies() {
    let path =
        std::env::temp_dir().join(format!("astra-snapshot-test-{}.sock", std::process::id()));
    let control = Control::bind(Some(path.clone())).unwrap();
    let task = tokio::spawn(async move {
        control
            .run_with_snapshot(
                |_| async { Ok(()) },
                || async {
                    Ok(ConfigSnapshot {
                        api_version: crate::API_VERSION,
                        pid: std::process::id(),
                        path: PathBuf::from("loaded.toml"),
                        text: "x".repeat(32 * 1024),
                        routing_text: Some("default_action = \"proxy:PROXY\"\n".into()),
                        node_files: vec![ConfigFileSnapshot {
                            path: PathBuf::from("loaded.nodes.toml"),
                            text: "n".repeat(1200 * 1024),
                        }],
                    })
                },
            )
            .await
            .unwrap();
    });
    let snapshot = config_snapshot(&path).await.unwrap();
    assert_eq!(snapshot.text.len(), 32 * 1024);
    assert_eq!(snapshot.path, PathBuf::from("loaded.toml"));
    assert_eq!(snapshot.pid, std::process::id());
    assert_eq!(
        snapshot.routing_text.as_deref(),
        Some("default_action = \"proxy:PROXY\"\n")
    );
    assert_eq!(snapshot.node_files.len(), 1);
    assert_eq!(snapshot.node_files[0].path, PathBuf::from("loaded.nodes.toml"));
    assert_eq!(snapshot.node_files[0].text.len(), 1200 * 1024);
    assert!(request(&path, Command::GetConfig).await.is_err());
    assert!(request(&path, Command::Status).await.is_ok());
    request(&path, Command::Stop).await.unwrap();
    task.await.unwrap();
}
#[tokio::test]
async fn status_version_rejection_stop_and_cleanup() {
    let path = std::env::temp_dir().join(format!("astra-ctl-test-{}.sock", std::process::id()));
    let control = Control::bind(Some(path.clone())).unwrap();
    let task = tokio::spawn(async move {
        control.shutdown().await.unwrap();
    });
    assert_eq!(
        request(&path, Command::Status).await.unwrap().pid,
        std::process::id()
    );
    let mut stream = astra_platform::platform::LocalStream::connect(&path)
        .await
        .unwrap();
    crate::send(
        &mut stream,
        &Request {
            api_version: 999,
            expected_boot_id: None,
            command: Command::Stop,
        },
    )
    .await
    .unwrap();
    assert!(crate::receive::<Status>(&mut stream).await.is_err());
    assert!(request(&path, Command::Status).await.is_ok());
    request(&path, Command::Stop).await.unwrap();
    task.await.unwrap();
    assert!(!path.exists());
}
#[tokio::test]
async fn slow_reload_streams_progress_without_blocking_status_or_runtime_push() {
    let path = std::env::temp_dir().join(format!("astra-concurrent-{}.sock", std::process::id()));
    let control = Control::bind(Some(path.clone())).unwrap();
    let entered = std::sync::Arc::new(tokio::sync::Notify::new());
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let (started, finish) = (entered.clone(), release.clone());
    let server = tokio::spawn(async move {
        control
            .run_with_runtime(
                move |_| {
                    let (started, finish) = (started.clone(), finish.clone());
                    async move {
                        crate::progress::report("Reload waiting", "test barrier");
                        started.notify_one();
                        finish.notified().await;
                        Ok(())
                    }
                },
                || async { Err("unused".into()) },
                |_| async { Err("unused".into()) },
                || async { Ok(()) },
                |_| async {
                    Ok(astra_model::runtime::Snapshot {
                        pid: std::process::id(),
                        ..Default::default()
                    })
                },
            )
            .await
            .unwrap();
    });
    let (progress, mut updates) = tokio::sync::watch::channel(None);
    let endpoint = path.clone();
    let reload = tokio::spawn(crate::progress::scope(progress, async move {
        request(&endpoint, Command::Reload { path: None }).await
    }));
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    assert!(!reload.is_finished());
    tokio::time::timeout(Duration::from_secs(1), async {
        assert_eq!(
            request(&path, Command::Status).await.unwrap().pid,
            std::process::id()
        );
        let mut push = watch_runtime(&path, 100).await.unwrap();
        for _ in 0..2 {
            let snapshot: Result<astra_model::runtime::Snapshot, String> =
                crate::receive_management(&mut push).await.unwrap();
            assert_eq!(snapshot.unwrap().pid, std::process::id());
        }
        loop {
            if updates
                .borrow_and_update()
                .as_ref()
                .is_some_and(|p| p.phase == "Reload waiting")
            {
                break;
            }
            updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    release.notify_one();
    reload.await.unwrap().unwrap();
    request(&path, Command::Stop).await.unwrap();
    server.await.unwrap();
}
#[test]
fn existing_socket_is_never_overwritten() {
    let path = std::env::temp_dir().join(format!("astra-ctl-existing-{}.sock", std::process::id()));
    std::fs::write(&path, "keep").unwrap();
    // Bind rejects existing regular files before creating a Tokio listener.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        assert!(Control::bind(Some(path.clone())).is_err());
    });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep");
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn v7_boot_id_rejection_pid_verification_watch_telemetry_inspect_and_runtime_commands() {
    use astra_model::{
        control::{ConnectionInspection, RouteExplanation},
        runtime::{Connection, RuntimeTelemetry, RuntimeView, Snapshot},
        ProcessInfo, RouteAction, RouteRequest, Target,
    };
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };

    let path = std::env::temp_dir().join(format!("astra-v7-test-{}.sock", std::process::id()));
    let upload = Arc::new(AtomicU64::new(1_000));
    let download = Arc::new(AtomicU64::new(5_000));
    let up = upload.clone();
    let down = download.clone();

    let control = Control::bind(Some(path.clone()))
        .unwrap()
        .with_telemetry_view(move || {
            let up = up.fetch_add(1_000, Ordering::SeqCst);
            let down = down.fetch_add(2_000, Ordering::SeqCst);
            async move {
                Ok(RuntimeView {
                    snapshot: Snapshot {
                        pid: std::process::id(),
                        upload: up,
                        download: down,
                        connections: vec![Connection {
                            id: 77,
                            source: Some("127.0.0.1:50000".into()),
                            host: "cdn.example.net".into(),
                            port: 443,
                            network: "tcp".into(),
                            inbound: "tun".into(),
                            outbound: "HK-01".into(),
                            upload: 120,
                            download: 450,
                            elapsed_ms: 800,
                            process: Some(ProcessInfo {
                                pid: 9412,
                                name: "Chrome".into(),
                                path: "/Applications/Google Chrome.app".into(),
                            }),
                        }],
                        ..Default::default()
                    },
                    telemetry: Some(RuntimeTelemetry {
                        host_boot_id: astra_platform::lifecycle::boot_id().into(),
                        ..Default::default()
                    }),
                })
            }
        })
        .with_inspect_connection(|id| async move {
            if id != 77 {
                return Err(format!("unknown connection {id}"));
            }
            Ok(ConnectionInspection {
                pid: std::process::id(),
                boot_id: astra_platform::lifecycle::boot_id().into(),
                connection: Connection {
                    id: 77,
                    source: Some("127.0.0.1:50000".into()),
                    host: "cdn.example.net".into(),
                    port: 443,
                    network: "tcp".into(),
                    inbound: "tun".into(),
                    outbound: "HK-01".into(),
                    upload: 120,
                    download: 450,
                    elapsed_ms: 800,
                    process: Some(ProcessInfo {
                        pid: 9412,
                        name: "Chrome".into(),
                        path: "/Applications/Google Chrome.app".into(),
                    }),
                },
                fake_ip: Some("198.18.0.45".parse().unwrap()),
                real_destination: Some("104.18.22.9:443".into()),
                original_domain: Some("cdn.example.net".into()),
                rule_number: Some(1),
                rule_summary: Some("domain_suffix: example.net".into()),
                condition: Some(("domain_suffix".into(), "example.net".into())),
                chain: None,
            })
        });

    let server = tokio::spawn(async move {
        control
            .run_with_runtime(
                |_| async { Ok(()) },
                || async { Err("unused".into()) },
                |req| async move {
                    Ok(RouteExplanation {
                        api_version: crate::API_VERSION,
                        pid: std::process::id(),
                        revision: 1,
                        config: PathBuf::from("test.toml"),
                        request: req,
                        action: RouteAction::Proxy("PROXY".into()),
                        path: "rule".into(),
                        default_action: "direct".into(),
                        condition: Some(("domain_suffix".into(), "example.net".into())),
                        rule_number: Some(1),
                    })
                },
                || async { Ok(()) },
                |command| async move {
                    match command {
                        astra_model::runtime::Command::TestGroup(group) => {
                            crate::progress::counted("Testing", format!("group {group}"), 1, 2);
                            Ok(Snapshot {
                                pid: std::process::id(),
                                ..Default::default()
                            })
                        }
                        astra_model::runtime::Command::TestNode { node, .. } => {
                            assert_eq!(node, "HK-01");
                            Ok(Snapshot {
                                pid: std::process::id(),
                                ..Default::default()
                            })
                        }
                        astra_model::runtime::Command::SelectFastest { group } => {
                            assert_eq!(group, "PROXY");
                            Ok(Snapshot {
                                pid: std::process::id(),
                                ..Default::default()
                            })
                        }
                        _ => Ok(Snapshot {
                            pid: std::process::id(),
                            ..Default::default()
                        }),
                    }
                },
            )
            .await
            .unwrap();
    });

    let id = identity(&path).await.unwrap();
    let pid = id.process.pid;
    let boot_id = id.boot_id.clone();

    // Wrong boot_id must be rejected immediately before executing command.
    assert!(request_verified(&path, pid, "wrong-boot", Command::Status)
        .await
        .is_err());

    // Wrong PID must be rejected by peer_process_id check.
    assert!(request_verified(&path, pid + 1, &boot_id, Command::Status)
        .await
        .is_err());

    // Valid instance helpers work end-to-end.
    let mut stream = crate::instance::watch_telemetry(&path, pid, &boot_id, 50)
        .await
        .unwrap();
    let first = stream.next().await.unwrap();
    assert_eq!(first.upload_bps, 0);
    assert_eq!(first.view.snapshot.connections.len(), 1);
    assert_eq!(
        first.view.snapshot.connections[0]
            .process
            .as_ref()
            .unwrap()
            .name,
        "Chrome"
    );
    let second = stream.next().await.unwrap();
    assert!(second.upload_bps > 0);
    assert!(second.download_bps > 0);
    assert!(second.process.rss_bytes.is_some());
    drop(stream);

    let inspected = crate::instance::inspect_connection(&path, pid, &boot_id, 77)
        .await
        .unwrap();
    assert_eq!(inspected.rule_number, Some(1));
    assert_eq!(
        inspected.fake_ip,
        Some("198.18.0.45".parse::<std::net::IpAddr>().unwrap())
    );
    assert!(crate::instance::inspect_connection(&path, pid, &boot_id, 999)
        .await
        .is_err());

    let explain = crate::instance::explain_route(
        &path,
        pid,
        &boot_id,
        RouteRequest {
            destination_ip: None,
            target: Target {
                host: "cdn.example.net".into(),
                port: 443,
            },
            network: astra_model::Network::Tcp,
            inbound: astra_model::Inbound::Tun,
            process: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(explain.rule_number, Some(1));

    crate::instance::test_node(&path, pid, &boot_id, Some("PROXY".into()), "HK-01".into())
        .await
        .unwrap();
    crate::instance::select_fastest(&path, pid, &boot_id, "PROXY".into())
        .await
        .unwrap();

    let (tx, mut rx) = tokio::sync::watch::channel(None);
    crate::instance::test_group_with_progress(&path, pid, &boot_id, "PROXY".into(), tx)
        .await
        .unwrap();
    let prog = rx.borrow_and_update().clone().unwrap();
    assert_eq!(prog.phase, "Testing");

    request_verified(&path, pid, &boot_id, Command::Stop)
        .await
        .unwrap();
    server.await.unwrap();
}
