use super::*;
use astra_ipc::management::ManagerClient;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::oneshot,
    task::JoinSet,
    time::{sleep, timeout},
};

async fn request(client: &ManagerClient, id: &str, body: RequestBody) -> ResponseBody {
    timeout(
        Duration::from_secs(10),
        client.request_v2(Request::new(id, body)),
    )
    .await
    .expect("management request timed out")
    .expect("management transport failed")
    .result
    .expect("management operation failed")
}

async fn task(client: &ManagerClient) -> Task {
    let ResponseBody::Task(task) = request(
        client,
        "observe-task",
        RequestBody::Query(Query::Task {
            operation_id: "refresh-once".into(),
        }),
    )
    .await
    else {
        panic!("expected a persisted task");
    };
    task
}

#[tokio::test]
#[ignore = "requires freshly built core binaries"]
async fn live_accepted_execute_survives_frontend_disconnect_and_is_not_replayed() {
    let binaries = std::env::var_os("ASTRA_UPDATE_TEST_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .to_owned()
        });
    assert!(
        binaries
            .join(astra_platform::platform::executable("astra-core"))
            .is_file(),
        "build astra-core and set ASTRA_UPDATE_TEST_BIN to its binary directory"
    );
    // macOS's default /var/folders temporary path can exceed sun_path after
    // adding service directories; never use a shared or predictable endpoint.
    let temporary = if cfg!(unix) {
        tempfile::Builder::new().prefix("ad-").tempdir_in("/tmp")
    } else {
        tempfile::Builder::new().prefix("ad-").tempdir()
    }
    .unwrap();
    crate::private_dir(temporary.path()).unwrap();
    let config = ManagerConfig {
        state_dir: temporary.path().join("state"),
        config_dir: temporary.path().join("config"),
        runtime_dir: Some(temporary.path().join("run")),
        bin_dir: binaries,
        ..ManagerConfig::default()
    };
    let endpoint = config.endpoint();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let observed_hits = hits.clone();
    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let mut children: JoinSet<Result<()>> = JoinSet::new();
    children.spawn(async move {
        let mut entered = Some(entered_tx);
        let mut release = Some(release_rx);
        loop {
            let (mut stream, _) = listener.accept().await?;
            let mut headers = Vec::new();
            while !headers.ends_with(b"\r\n\r\n") {
                anyhow::ensure!(headers.len() < 8192, "oversized fixture request");
                headers.push(stream.read_u8().await?);
            }
            observed_hits.fetch_add(1, Ordering::SeqCst);
            if let Some(entered) = entered.take() {
                entered.send(()).unwrap();
                release.take().unwrap().await.unwrap();
            }
            let body = "proxies: [{name: fetched, type: http, server: 127.0.0.1, port: 1234}]";
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await?;
        }
    });
    let service = children.spawn(run_config(config));
    timeout(Duration::from_secs(10), async {
        while !endpoint.exists() {
            assert!(!service.is_finished(), "manager exited before binding IPC");
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let client = ManagerClient::new(endpoint.clone());
    let source = temporary.path().join("proxy.toml");
    let text = format!("socks5_listen='127.0.0.1:1080'\n[subscriptions.remote]\nurl='http://{address}/sub'\nproxy='DIRECT'\n");
    std::fs::write(&source, &text).unwrap();
    std::fs::write(
        astra_model::config::routing::routing_path_for(&source),
        "default_action='direct'\n",
    )
    .unwrap();
    request(
        &client,
        "register",
        RequestBody::Execute {
            operation_id: "register-proxy".into(),
            command: Command::Add {
                name: "proxy".into(),
                config: source.clone(),
            },
        },
    )
    .await;
    let refresh = RequestBody::Execute {
        operation_id: "refresh-once".into(),
        command: Command::UpdateSubscriptions {
            instance: "proxy".into(),
        },
    };
    let original_client = client.clone();
    let original_request = Request::new("original-frontend", refresh.clone());
    let frontend = tokio::spawn(async move { original_client.request_v2(original_request).await });
    // The real core has reached HTTP and the task is durably Running before
    // losing observation. No sleep determines when the client is disconnected.
    timeout(Duration::from_secs(10), entered_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(task(&client).await.state, TaskState::Running));
    frontend.abort();
    assert!(frontend.await.unwrap_err().is_cancelled());
    assert!(matches!(task(&client).await.state, TaskState::Running));
    release_tx.send(()).unwrap();
    let finished = timeout(Duration::from_secs(15), async {
        loop {
            let task = task(&client).await;
            if !matches!(task.state, TaskState::Running) {
                break task;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        matches!(finished.state, TaskState::Complete),
        "{finished:?}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let nodes = request(
        &client,
        "read-refreshed-nodes",
        RequestBody::Query(Query::SubscriptionNodes {
            instance: "proxy".into(),
        }),
    )
    .await;
    assert!(
        matches!(nodes, ResponseBody::SubscriptionNodes(nodes) if nodes["remote"].tags == ["fetched"])
    );
    let replay = request(&client, "reconnected-frontend", refresh).await;
    assert!(matches!(replay, ResponseBody::Done { message } if message.contains("Updated 1")));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "operation was executed twice"
    );
    assert_eq!(
        serde_json::to_value(task(&client).await).unwrap(),
        serde_json::to_value(finished).unwrap(),
        "reconciliation must preserve the original durable outcome"
    );
    assert_eq!(
        std::fs::read_to_string(temporary.path().join("state/backups/proxy.toml.bak")).unwrap(),
        text
    );
    assert!(
        std::fs::read_to_string(temporary.path().join("proxy.remote.nodes.toml"))
            .unwrap()
            .contains("fetched")
    );
    request(
        &client,
        "shutdown",
        RequestBody::Execute {
            operation_id: "stop-manager".into(),
            command: Command::Shutdown,
        },
    )
    .await;
    timeout(Duration::from_secs(5), children.join_next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(service.is_finished());
    assert!(!endpoint.exists());
    children.shutdown().await;
}

/// Exercise real IPC and an owned diagnostic process without a prebuilt core or
/// external network. The FIFO holds the subprocess at a deterministic checkpoint.
#[cfg(unix)]
#[tokio::test]
async fn network_job_survives_ipc_disconnect_and_reconnect_does_not_spawn_twice() {
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    let temporary = tempfile::Builder::new()
        .prefix("nd-")
        .tempdir_in("/tmp")
        .unwrap();
    let canonical_root = std::fs::canonicalize(temporary.path()).unwrap();
    let root = canonical_root.as_path();
    let config = ManagerConfig {
        state_dir: root.join("state"),
        config_dir: root.join("config"),
        runtime_dir: Some(root.join("runtime")),
        bin_dir: root.join("bin"),
        ..Default::default()
    };
    for directory in [&config.state_dir, &config.config_dir, &config.bin_dir] {
        crate::private_dir(directory).unwrap();
    }
    let source = config.config_dir.join("proxy.toml");
    std::fs::write(&source, "auto_start=false\n").unwrap();
    let gate_path = source.with_extension("toml.gate");
    let gate_name = std::ffi::CString::new(gate_path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(gate_name.as_ptr(), 0o600) }, 0);
    // Holding both ends lets the test release the read without creating a
    // blocking helper task, including on early test failure.
    let mut gate = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&gate_path)
        .unwrap();
    let script = r#"#!/bin/sh
set -eu
if [ "$1" = --check-stdin ]; then cat >/dev/null; exit 0; fi
[ "$1" = "--network-diagnostics-stream" ]
IFS= read -r payload || :
case "$payload" in
  *'"config":""'*) ;;
  *) printf 'system probe unexpectedly loaded a profile' >&2; exit 3 ;;
esac
printf '%s\n' "$$" >> "$2.launches"
printf '%s\n' '{"event":"started","egress":"system","probe":"TCP local fixture","note":"local process fixture","running_config":false}'
printf '%s\n' '{"event":"attempt","seq":1,"rtt_ms":1.0,"detail":"before disconnect","error":null}'
IFS= read -r release < "$2.gate"
printf '%s\n' '{"event":"attempt","seq":2,"rtt_ms":1.0,"detail":"after reconnect","error":null}'
printf '%s\n' '{"event":"summary","sent":2,"received":2,"min_ms":1.0,"avg_ms":1.0,"max_ms":1.0}'
printf '%s\n' '{"event":"done"}'
"#;
    for name in ["astra-core", "astra-diagnostic-fixture"] {
        let binary = config.bin_dir.join(name);
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let endpoint = config.endpoint();
    let mut service = JoinSet::new();
    let running = service.spawn(run_config(config));
    timeout(Duration::from_secs(5), async {
        while !endpoint.exists() {
            assert!(
                !running.is_finished(),
                "manager stopped before IPC was ready"
            );
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let client = ManagerClient::new(endpoint.clone());
    // Ensure the actor initialized, not just the IPC listener.
    request(&client, "ready", RequestBody::Query(Query::Hello)).await;
    request(
        &client,
        "add-proxy",
        RequestBody::Execute {
            operation_id: "add-proxy".into(),
            command: Command::Add {
                name: "proxy".into(),
                config: source.clone(),
            },
        },
    )
    .await;
    let command = RequestBody::Execute {
        operation_id: "network-once".into(),
        command: Command::NetworkDiagnostics {
            instance: "proxy".into(),
            request: NetworkDiagnosticsRequest {
                egress: astra_model::nettool::Egress::System,
                probe: astra_model::nettool::Probe::Tcp {
                    host: "127.0.0.1".into(),
                    port: 9,
                },
                count: 2,
                interval_ms: 0,
                timeout_ms: 100,
                resolver: None,
                family: None,
            },
        },
    };
    let mut connection = astra_platform::platform::connect_trusted(&endpoint)
        .await
        .unwrap();
    astra_ipc::management::client::send(
        &mut connection,
        &Request::new("disconnected-frontend", command.clone()),
    )
    .await
    .unwrap();
    // Disconnect before reading the acceptance; the operation ID is the only
    // durable correlation the reconnecting frontend has.
    drop(connection);
    let report = timeout(Duration::from_secs(5), async {
        loop {
            let response = client
                .request_v2(Request::new(
                    "poll",
                    RequestBody::Query(Query::NetworkReport {
                        operation_id: "network-once".into(),
                        cursor: None,
                    }),
                ))
                .await
                .unwrap();
            if let Ok(ResponseBody::NetworkReport(report)) = response.result {
                assert!(
                    !report.state.terminal(),
                    "fixture stopped before release: {report:?}"
                );
                if report
                    .items
                    .iter()
                    .any(|item| item.data["event"] == "attempt")
                {
                    break report;
                }
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(report.state, NetworkState::Running);
    let launches = source.with_extension("toml.launches");
    let original_launch = std::fs::read_to_string(&launches).unwrap();
    let pid: i32 = original_launch.trim().parse().unwrap();
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
    let repeated = request(&client, "reconnect", command.clone()).await;
    assert!(matches!(
        repeated,
        ResponseBody::Task(Task {
            state: TaskState::Running,
            ..
        })
    ));
    assert_eq!(std::fs::read_to_string(&launches).unwrap(), original_launch);
    // A real serialized configuration operation still completes while the
    // diagnostic subprocess remains held at its checkpoint.
    let clone = source.parent().unwrap().join("copy.toml");
    request(
        &client,
        "clone-config",
        RequestBody::Execute {
            operation_id: "clone-during-diagnostic".into(),
            command: Command::CloneConfig {
                instance: "proxy".into(),
                destination: clone.clone(),
            },
        },
    )
    .await;
    assert_eq!(
        std::fs::read(&clone).unwrap(),
        std::fs::read(&source).unwrap()
    );
    std::io::Write::write_all(&mut gate, b"release\n").unwrap();
    let finished = timeout(Duration::from_secs(5), async {
        loop {
            let ResponseBody::NetworkReport(report) = request(
                &client,
                "poll-finish",
                RequestBody::Query(Query::NetworkReport {
                    operation_id: "network-once".into(),
                    cursor: None,
                }),
            )
            .await
            else {
                panic!("expected report")
            };
            if report.state.terminal() {
                break report;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(finished.state, NetworkState::Complete);
    assert_eq!(
        finished
            .items
            .iter()
            .filter(|item| item.data["event"] == "attempt")
            .count(),
        2
    );
    assert_eq!(
        unsafe { libc::kill(pid, 0) },
        -1,
        "complete must imply process reaped"
    );
    let repeated = request(&client, "repeat-completed", command).await;
    assert!(matches!(
        repeated,
        ResponseBody::Task(Task {
            state: TaskState::Complete,
            ..
        })
    ));
    assert_eq!(std::fs::read_to_string(&launches).unwrap(), original_launch);
    request(
        &client,
        "shutdown",
        RequestBody::Execute {
            operation_id: "shutdown-fixture".into(),
            command: Command::Shutdown,
        },
    )
    .await;
    timeout(Duration::from_secs(5), service.join_next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(running.is_finished());
    assert!(!endpoint.exists());
}

fn ipc_test_dir() -> tempfile::TempDir {
    if cfg!(unix) {
        tempfile::Builder::new()
            .prefix("ipc-")
            .tempdir_in("/tmp")
            .unwrap()
    } else {
        tempfile::Builder::new().prefix("ipc-").tempdir().unwrap()
    }
}

async fn start_ipc_service(
    root: &std::path::Path,
    ipc_connections: usize,
) -> (
    std::path::PathBuf,
    JoinSet<Result<()>>,
) {
    crate::private_dir(root).unwrap();
    let bin_dir = root.join("bin");
    crate::private_dir(&bin_dir).unwrap();
    let mut config = ManagerConfig {
        state_dir: root.join("state"),
        config_dir: root.join("config"),
        runtime_dir: Some(root.join("run")),
        bin_dir,
        ..ManagerConfig::default()
    };
    config.limits.ipc_connections = ipc_connections;
    let endpoint = config.endpoint();
    let mut service = JoinSet::new();
    let task = service.spawn(run_config(config));
    timeout(Duration::from_secs(10), async {
        while !endpoint.exists() {
            assert!(!task.is_finished(), "manager exited before binding IPC");
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    (endpoint, service)
}

#[tokio::test]
async fn aborted_events_and_queries_release_ipc_permits_without_broken_pipe() {
    let temporary = ipc_test_dir();
    let (endpoint, mut service) = start_ipc_service(temporary.path(), 8).await;
    let client = ManagerClient::new(endpoint.clone());

    // Ensure actor & listener are ready before flooding aborted long-polls.
    request(&client, "ready", RequestBody::Query(Query::Hello)).await;

    for idx in 0..32 {
        let mut conn = astra_platform::platform::connect_trusted(&endpoint)
            .await
            .unwrap();
        astra_ipc::management::client::send(
            &mut conn,
            &Request::new(
                format!("aborted-events-{idx}"),
                RequestBody::Query(Query::Events {
                    cursor: 0,
                    wait_ms: 25_000,
                }),
            ),
        )
        .await
        .unwrap();
        sleep(Duration::from_millis(10)).await;
        drop(conn);
    }

    sleep(Duration::from_millis(60)).await;
    let hello = request(&client, "after-aborts", RequestBody::Query(Query::Hello)).await;
    assert!(matches!(hello, ResponseBody::Hello(_)));

    request(
        &client,
        "shutdown",
        RequestBody::Execute {
            operation_id: "shutdown-aborts".into(),
            command: Command::Shutdown,
        },
    )
    .await;
    timeout(Duration::from_secs(5), service.join_next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn saturated_ipc_connections_return_structured_conflict_not_broken_pipe() {
    let temporary = ipc_test_dir();
    let (endpoint, mut service) = start_ipc_service(temporary.path(), 8).await;
    let client = ManagerClient::new(endpoint.clone());
    request(&client, "ready", RequestBody::Query(Query::Hello)).await;

    // 1. Saturate events_capacity (= 4 for ipc_connections = 8): 5th subscriber gets Conflict,
    // while short non-Events Query::Hello still succeeds immediately.
    let mut event_holders = JoinSet::new();
    for idx in 0..4 {
        let c = client.clone();
        event_holders.spawn(async move {
            c.request_v2(Request::new(
                format!("hold-events-{idx}"),
                RequestBody::Query(Query::Events {
                    cursor: 0,
                    wait_ms: 25_000,
                }),
            ))
            .await
        });
    }
    sleep(Duration::from_millis(50)).await;
    let hello_during_events = request(&client, "hello-with-events", RequestBody::Query(Query::Hello)).await;
    assert!(matches!(hello_during_events, ResponseBody::Hello(_)));

    let fifth_event = timeout(
        Duration::from_secs(5),
        client.request_v2(Request::new(
            "fifth-event",
            RequestBody::Query(Query::Events {
                cursor: 0,
                wait_ms: 25_000,
            }),
        )),
    )
    .await
    .unwrap()
    .expect("5th event subscriber should get structured error, not EPIPE");
    let Err(ApiError { code, message, .. }) = fifth_event.result else {
        panic!("expected Conflict error when events_capacity is full");
    };
    assert!(matches!(code, ErrorCode::Conflict), "{code:?}: {message}");
    assert!(message.contains("event stream"), "{message}");

    event_holders.abort_all();
    while event_holders.join_next().await.is_some() {}
    sleep(Duration::from_millis(60)).await;

    // 2. Saturate all 8 capacity slots past the 2s promotion window: 9th client on overflow
    // receives structured ErrorCode::Conflict instead of raw Broken pipe.
    let mut slot_holders = Vec::new();
    for _ in 0..8 {
        slot_holders.push(
            astra_platform::platform::connect_trusted(&endpoint)
                .await
                .unwrap(),
        );
    }
    sleep(Duration::from_millis(40)).await;

    let ninth = timeout(
        Duration::from_secs(6),
        client.request_v2(Request::new(
            "ninth-overflow",
            RequestBody::Query(Query::Hello),
        )),
    )
    .await
    .unwrap()
    .expect("9th overflow client must receive structured Conflict response, not EPIPE");
    let Err(ApiError { code, message, .. }) = ninth.result else {
        panic!("expected Conflict when capacity slots are saturated");
    };
    assert!(matches!(code, ErrorCode::Conflict), "{code:?}: {message}");
    assert!(message.contains("busy"), "{message}");

    // Releasing the saturated holders lets subsequent queries succeed again.
    drop(slot_holders);
    sleep(Duration::from_millis(60)).await;
    let recovered = request(&client, "recovered-hello", RequestBody::Query(Query::Hello)).await;
    assert!(matches!(recovered, ResponseBody::Hello(_)));

    request(
        &client,
        "shutdown",
        RequestBody::Execute {
            operation_id: "shutdown-saturated".into(),
            command: Command::Shutdown,
        },
    )
    .await;
    timeout(Duration::from_secs(5), service.join_next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn amv3_and_amv2_dual_stack_coexistence_and_concurrent_multiplexed_rpcs() {
    let temporary = ipc_test_dir();
    let (endpoint, mut service) = start_ipc_service(temporary.path(), 8).await;
    let v2_client = ManagerClient::new(endpoint.clone());

    // Warm up and verify AMV2 works.
    let v2_hello = request(&v2_client, "v2-ready", RequestBody::Query(Query::Hello)).await;
    assert!(matches!(v2_hello, ResponseBody::Hello(_)));

    // Run 32 concurrent AMV3 RPCs over the single pooled persistent socket alongside AMV2 calls.
    let mut tasks = JoinSet::new();
    for idx in 0..32 {
        let ep = endpoint.clone();
        tasks.spawn(async move {
            let body = if idx % 2 == 0 {
                RequestBody::Query(Query::Hello)
            } else {
                RequestBody::Query(Query::Instances)
            };
            let resp = astra_ipc::management::v3::request_pooled(
                &ep,
                Request::new(format!("v3-concurrent-{idx}"), body),
            )
            .await
            .expect("AMV3 pooled RPC failed");
            assert_eq!(resp.id, format!("v3-concurrent-{idx}"));
            resp.result.expect("AMV3 RPC returned error")
        });
    }
    for idx in 0..4 {
        let c = v2_client.clone();
        tasks.spawn(async move {
            request(
                &c,
                &format!("v2-concurrent-{idx}"),
                RequestBody::Query(Query::Hello),
            )
            .await
        });
    }
    let mut completed = 0usize;
    while let Some(res) = tasks.join_next().await {
        res.unwrap();
        completed += 1;
    }
    assert_eq!(completed, 36);

    astra_ipc::management::v3::evict_endpoint(&endpoint).await;
    request(
        &v2_client,
        "shutdown",
        RequestBody::Execute {
            operation_id: "shutdown-dual-stack".into(),
            command: Command::Shutdown,
        },
    )
    .await;
    timeout(Duration::from_secs(5), service.join_next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn amv3_push_stream_delivers_instances_updated_under_50ms() {
    use std::os::unix::fs::PermissionsExt;
    let temporary = ipc_test_dir();
    let (endpoint, mut service) = start_ipc_service(temporary.path(), 8).await;

    let stub_core = temporary.path().join("bin").join("astra-core");
    std::fs::write(
        &stub_core,
        "#!/bin/sh\nif [ \"$1\" = --check-stdin ]; then cat >/dev/null; exit 0; fi\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&stub_core, std::fs::Permissions::from_mode(0o700)).unwrap();

    // Ensure actor is ready before subscribing.
    let hello = astra_ipc::management::v3::request_pooled(
        &endpoint,
        Request::new("v3-ready", RequestBody::Query(Query::Hello)),
    )
    .await
    .unwrap();
    assert!(matches!(hello.result.unwrap(), ResponseBody::Hello(_)));

    let mut events_rx = astra_ipc::management::v3::subscribe_events(&endpoint)
        .await
        .expect("AMV3 subscribe_events failed");
    // Give the server task a brief moment to register the watch receiver.
    sleep(Duration::from_millis(20)).await;

    let source = temporary.path().join("config").join("push-demo.toml");
    std::fs::write(&source, "auto_start=false\n").unwrap();

    let create_resp = astra_ipc::management::v3::request_pooled(
        &endpoint,
        Request::new(
            "add-push-demo",
            RequestBody::Execute {
                operation_id: "op-add-push-demo".into(),
                command: Command::Add {
                    name: "push-demo".into(),
                    config: source,
                },
            },
        ),
    )
    .await
    .unwrap();
    create_resp.result.expect("Command::Add failed");

    let started = tokio::time::Instant::now();
    let push_latency = timeout(Duration::from_secs(2), async {
        loop {
            match events_rx.recv().await {
                Some(astra_ipc::management::v3::PushEvent::InstancesUpdated {
                    cursor,
                    instances_json,
                }) => {
                    if cursor > 0 && instances_json.contains("push-demo") {
                        return started.elapsed();
                    }
                }
                Some(_) => continue,
                None => panic!("push stream closed unexpectedly"),
            }
        }
    })
    .await
    .expect("timed out waiting for PushEvent::InstancesUpdated");

    assert!(
        push_latency < Duration::from_millis(50),
        "expected PushEvent delivery under 50ms, took {push_latency:?}"
    );

    drop(events_rx);
    astra_ipc::management::v3::evict_endpoint(&endpoint).await;
    let v2_client = ManagerClient::new(endpoint.clone());
    request(
        &v2_client,
        "shutdown",
        RequestBody::Execute {
            operation_id: "shutdown-push-stream".into(),
            command: Command::Shutdown,
        },
    )
    .await;
    timeout(Duration::from_secs(5), service.join_next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn amv3_client_disconnect_releases_permits_and_cleans_up_subscriptions() {
    let temporary = ipc_test_dir();
    let (endpoint, mut service) = start_ipc_service(temporary.path(), 6).await;

    // Open and drop 12 distinct AMV3 clients with active subscriptions (> ipc_connections=6
    // and > events_capacity=3). All permits & subscription tasks must clean up immediately on EOF.
    for idx in 0..12 {
        let client = astra_ipc::management::v3::Amv3Client::connect(endpoint.clone())
            .await
            .expect("AMV3 connect failed");
        let _sub = client.subscribe(0).await.expect("AMV3 subscribe failed");
        let resp = client
            .request(Request::new(
                format!("ephemeral-{idx}"),
                RequestBody::Query(Query::Hello),
            ))
            .await
            .expect("AMV3 hello failed");
        assert!(matches!(resp.result.unwrap(), ResponseBody::Hello(_)));
        drop(_sub);
        drop(client);
        sleep(Duration::from_millis(5)).await;
    }

    sleep(Duration::from_millis(50)).await;
    let recovered = astra_ipc::management::v3::request_pooled(
        &endpoint,
        Request::new("after-disconnects", RequestBody::Query(Query::Hello)),
    )
    .await
    .expect("AMV3 request after disconnects failed");
    assert!(matches!(recovered.result.unwrap(), ResponseBody::Hello(_)));

    astra_ipc::management::v3::evict_endpoint(&endpoint).await;
    let v2_client = ManagerClient::new(endpoint.clone());
    request(
        &v2_client,
        "shutdown",
        RequestBody::Execute {
            operation_id: "shutdown-disconnects".into(),
            command: Command::Shutdown,
        },
    )
    .await;
    timeout(Duration::from_secs(5), service.join_next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .unwrap();
}
