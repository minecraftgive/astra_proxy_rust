use super::*;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU64, Ordering};
static NEXT: AtomicU64 = AtomicU64::new(0);
fn test_binaries() -> PathBuf {
    std::env::var_os("ASTRA_UPDATE_TEST_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .to_owned()
        })
}
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "at-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(windows)]
#[tokio::test]
async fn windows_elevation_warning_reaches_log_and_progress_from_blocking_worker() {
    let temp = Temp::new();
    let directory = temp.0.join("owned");
    astra_platform::elevation::create_private_directory(&directory).unwrap();
    let log = directory.join("proxy.log");
    let worker_log = log.clone();
    let (sender, mut receiver) = tokio::sync::watch::channel(None);
    astra_ipc::progress::scope(sender, async move {
        let progress = astra_ipc::progress::sender();
        tokio::task::spawn_blocking(move || {
            assert!(astra_ipc::progress::sender().is_none());
            report_windows_elevation_warning(
                &worker_log,
                "proxy",
                progress.as_ref(),
                "The core directory is user-writable; continuing TUN elevation",
            );
        })
        .await
        .unwrap();
    })
    .await;
    let event = receiver.borrow_and_update().clone().unwrap();
    assert_eq!(event.phase, "Waiting for administrator approval");
    assert!(event
        .detail
        .contains("WARN The core directory is user-writable"));
    assert!(event.detail.contains("approve the Windows UAC prompt"));
    let text = fs::read_to_string(log).unwrap();
    assert!(text.contains("WARN installation:"));
    assert!(text.contains("continuing TUN elevation"));
}

#[tokio::test]
#[ignore = "requires freshly built core binary"]
async fn platform_warnings_reach_validation_and_save_without_rewriting_ignored_options() {
    let temp = Temp::new();
    let mut manager = Manager::load(temp.0.join("state"), test_binaries())
        .await
        .unwrap();
    let config = temp.0.join("client.toml");
    let listen = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let original = format!("mixed_listen = '{listen}'\n");
    fs::write(&config, &original).unwrap();
    fs::write(
        config.with_extension("routing.toml"),
        "default_action = 'direct'\n",
    )
    .unwrap();
    manager
        .insert_test_instance(SupervisedInstance {
            name: "client".into(),
            kind: CoreKind::Core,
            config: config.clone(),
        })
        .await
        .unwrap();
    let (option, foreign) = if cfg!(windows) {
        ("tproxy", "[tproxy]\nlisten = 'invalid here'\n")
    } else {
        (
            "process_bindings",
            "[process_bindings.browser]\nkind = 'invalid here'\n",
        )
    };
    let draft = format!("{original}# keep for the other host\n{foreign}");
    let outcome = manager
        .save_typed("client".into(), original, draft.clone())
        .await
        .unwrap();
    assert!(outcome.message.contains("WARN") && outcome.message.contains(option));
    let checked = manager.execute_validate("client".into()).await.unwrap();
    assert!(checked.contains("WARN") && checked.contains(option));
    let started = manager.execute_start("client".into()).await.unwrap();
    manager.stop("client").await.unwrap();
    assert!(
        matches!(started, StartOutcome::Started { message } if message.contains("WARN") && message.contains(option))
    );
    let error = manager
        .save_typed("client".into(), draft.clone(), foreign.into())
        .await
        .unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("WARN") && message.contains("at least one inbound"));
    assert_eq!(fs::read_to_string(&config).unwrap(), draft);
}

#[tokio::test]
async fn silent_start_never_creates_a_missing_configuration() {
    let temp = Temp::new();
    let mut manager = Manager::load(temp.0.clone(), temp.0.join("no-binaries"))
        .await
        .unwrap();
    let missing = temp.0.join("missing.toml");
    manager
        .insert_test_instance(SupervisedInstance {
            name: "missing".into(),
            kind: CoreKind::Core,
            config: missing.clone(),
        })
        .await
        .unwrap();
    assert!(manager
        .execute(SupervisorCommand::StartSilent("missing".into()))
        .await
        .is_err());
    assert!(!missing.exists());
    assert!(manager.running.is_empty());
}

#[cfg(windows)]
#[tokio::test]
async fn silent_start_rejects_tun_for_core_before_spawning() {
    if astra_platform::elevation::is_elevated().unwrap()
        || astra_platform::windows_service::installed().unwrap()
    {
        // An elevated manager or an explicitly registered privilege service
        // is allowed to start silently. This fixture exercises no authorization.
        return;
    }
    let temp = Temp::new();
    private_dir(&temp.0.join("state")).unwrap();
    let mut manager = Manager::load_with_runtime(
        temp.0.join("state"),
        temp.0.join("config"),
        temp.0.join("no-binaries"),
        Some(temp.0.join("runtime")),
    )
    .await
    .unwrap();
    let config = temp.0.join("proxy.toml");
    fs::write(&config, "socks5_listen='127.0.0.1:1080'\n").unwrap();
    manager
        .insert_test_instance(SupervisedInstance {
            name: "proxy".into(),
            kind: CoreKind::Core,
            config: config.clone(),
        })
        .await
        .unwrap();
    let overrides =
        astra_platform::storage::runtime_path_in(&manager.runtime_dir, &config, "overrides")
            .unwrap();
    astra_platform::storage::write_json(
        &overrides,
        &astra_model::runtime::Overrides {
            tun: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    let error = manager
        .execute(SupervisorCommand::StartSilent("proxy".into()))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("needs administrator permission"),
        "{error:#}"
    );
    assert!(manager.running.is_empty());
    assert!(astra_platform::log_sessions::current(&manager.home, "proxy").is_none());
    // The final spawn path also enforces the TUN elevation policy.
    let error = manager
        .start_with_options("proxy", None, false, false)
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("needs administrator permission"),
        "{error:#}"
    );
    assert!(manager.running.is_empty());
}

#[cfg(windows)]
#[tokio::test]
async fn silent_start_process_capture_proceeds_without_elevation() {
    let temp = Temp::new();
    let mut manager = Manager::load(temp.0.clone(), temp.0.join("no-binaries"))
        .await
        .unwrap();
    let config = temp.0.join("proxy.toml");
    fs::write(
        &config,
        r"[process_bindings.'C:\Apps\example.exe']
kind='block'
",
    )
    .unwrap();
    let instance = SupervisedInstance {
        name: "proxy".into(),
        kind: CoreKind::Core,
        config,
    };
    assert!(!manager.needs_elevation(&instance).unwrap());
    manager.insert_test_instance(instance).await.unwrap();
    let error = manager
        .execute(SupervisorCommand::StartSilent("proxy".into()))
        .await
        .unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<std::io::Error>()
            .map(std::io::Error::kind),
        Some(std::io::ErrorKind::NotFound),
        "expected missing validation executable, got {error:#}"
    );
    assert!(manager.running.is_empty());
}
#[cfg(windows)]
#[tokio::test]
async fn control_endpoint_recovery_preserves_live_and_unknown_owners() {
    let temp = Temp::new();
    let path = temp.0.join("t2.sock");
    prepare_control_endpoint(&path).await.unwrap();
    fs::write(&path, b"").unwrap();
    prepare_control_endpoint(&path).await.unwrap();
    assert!(!path.exists());
    fs::write(&path, b"not a marker").unwrap();
    assert!(prepare_control_endpoint(&path).await.is_err());
    assert_eq!(fs::read(&path).unwrap(), b"not a marker");
    fs::remove_file(&path).unwrap();
    let control = control::Control::bind(Some(path.clone())).unwrap();
    let server = tokio::spawn(async move { control.shutdown().await });
    let error = prepare_control_endpoint(&path).await.unwrap_err();
    assert!(format!("{error:#}").contains(&format!("running core PID {}", std::process::id())));
    assert!(path.exists());
    assert_eq!(
        control::request(&path, Command::Status).await.unwrap().pid,
        std::process::id()
    );
    control::request(&path, Command::Stop).await.unwrap();
    server.await.unwrap().unwrap();
    let unresponsive = UnixListener::bind(&path).unwrap();
    assert!(prepare_control_endpoint(&path).await.is_err());
    assert!(
        path.exists(),
        "an unresponsive server still owns its endpoint"
    );
    drop(unresponsive);
}
#[tokio::test]
async fn node_suggestions_use_full_tags_from_core_and_never_include_credentials() {
    let temp = Temp::new();
    let mut manager = Manager::load(temp.0.clone(), PathBuf::new()).await.unwrap();
    for (name, kind) in [("p1", CoreKind::Core), ("p2", CoreKind::Core)] {
        manager
            .insert_test_instance(SupervisedInstance {
                name: name.into(),
                kind,
                config: temp.0.join(format!("{name}.toml")),
            })
            .await
            .unwrap();
    }
    let mut config = String::from("socks5_listen='127.0.0.1:1080'\n");
    for i in 0..9 {
        config.push_str(&format!("[[outbounds]]\nkind='socks5'\ntag='节点-{i}'\nserver='127.0.0.1:1080'\npassword='secret-should-not-leak'\n"));
    }
    fs::write(temp.0.join("p1.toml"), config).unwrap();
    fs::write(
        temp.0.join("p2.toml"),
        "[[outbounds]]\nkind='socks5'\ntag='other'\nserver='127.0.0.1:1080'\n",
    )
    .unwrap();
    let tags = manager.node_tags("p1").unwrap();
    assert!(!tags
        .iter()
        .any(|tag| tag.contains("secret-should-not-leak")));
    assert_eq!(tags.len(), 10);
    assert!(tags.contains(&"节点-8".into()));
    assert!(!tags.contains(&"other".into()));
    assert_eq!(manager.node_tags("p2").unwrap(), ["PROXY", "other"]);
    assert!(manager.node_tags("missing").is_err());
    let path = temp.0.join("p1.toml");
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str("\n[proxy_groups.choose]\nmode='select'\nmembers=['节点-0','节点-8']\n");
    fs::write(&path, text).unwrap();
    assert!(manager.node_tags("p1").unwrap().contains(&"choose".into()));

    let old = "[subscription]\nurl='https://example.test/sub'\n";
    fs::write(&path, old).unwrap();
    assert!(manager
        .node_tags("p1")
        .unwrap()
        .contains(&"subscription".into()));
    assert_eq!(fs::read_to_string(path).unwrap(), old);
    fs::write(temp.0.join("p2.toml"), "invalid TOML").unwrap();
    assert!(manager.node_tags("p2").unwrap().is_empty());
}
#[tokio::test]
async fn diagnostic_plan_freezes_saved_configuration_and_rejects_server_instances() {
    let temp = Temp::new();
    let path = temp.0.join("proxy.toml");
    fs::write(&path, "auto_start=false\n").unwrap();
    let mut manager = Manager::load(temp.0.clone(), PathBuf::from("unused"))
        .await
        .unwrap();
    manager
        .insert_test_instance(SupervisedInstance {
            name: "proxy".into(),
            kind: CoreKind::Core,
            config: path.clone(),
        })
        .await
        .unwrap();
    let plan = manager.diagnostic_plan("proxy").unwrap();
    fs::write(&path, "changed after request").unwrap();
    assert_eq!(plan.text, "auto_start=false\n");
    assert!(!plan.running);
    manager.registry.instances[0].kind = CoreKind::Server;
    assert!(manager.diagnostic_plan("proxy").is_err());
}
#[tokio::test]
#[ignore = "requires freshly built core binaries"]
async fn live_diagnostics_stream_updates_early_and_cancel_closes_core() {
    use astra_ipc::management::config::ManagerConfig;
    use astra_model::diagnostics::Event;
    use tokio::io::AsyncReadExt;
    let temp = Temp::new();
    let home = temp.0.join("state");
    let bin = test_binaries();
    let slow = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = slow.local_addr().unwrap();
    let fast = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fast_address = fast.local_addr().unwrap();
    let peer = tokio::spawn(async move {
        let (mut stream, _) = slow.accept().await.unwrap();
        let mut greeting = [0; 3];
        stream.read_exact(&mut greeting).await.unwrap();
        assert!(stream.read_u8().await.is_err());
    });
    let quick = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut stream, _) = fast.accept().await.unwrap();
            let mut greeting = [0; 3];
            stream.read_exact(&mut greeting).await.unwrap();
        }
    });
    let source = temp.0.join("proxy.toml");
    fs::write(&source,format!("socks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='socks5'\ntag='slow'\nserver='{address}'\n[[outbounds]]\nkind='socks5'\ntag='fast'\nserver='{fast_address}'\n")).unwrap();
    fs::write(
        temp.0.join("proxy.routing.toml"),
        "default_action='proxy:slow'\n",
    )
    .unwrap();
    let service = crate::agent::AgentService::new(ManagerConfig {
        state_dir: home.clone(),
        config_dir: home.join("config"),
        bin_dir: bin,
        ..Default::default()
    })
    .unwrap();
    let task = service.start_native().await.unwrap();
    let supervisor = service.supervisor().unwrap().clone();
    supervisor
        .execute(SupervisorCommand::Add(SupervisedInstance {
            name: "proxy".into(),
            kind: CoreKind::Core,
            config: source,
        }))
        .await
        .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let diag_supervisor = supervisor.clone();
    let diag = tokio::spawn(async move {
        diag_supervisor
            .diagnostics("proxy", vec!["slow".into(), "fast".into()], tx)
            .await
    });
    timeout(Duration::from_secs(2), async {
        while let Some(event) = rx.recv().await {
            if let Event::Finished { probe } = event {
                assert_eq!(probe.outbound, "fast");
                break;
            }
        }
    })
    .await
    .expect("fast result must arrive while slow node is still pending");
    timeout(Duration::from_secs(1), supervisor.list())
        .await
        .unwrap()
        .unwrap();
    diag.abort();
    drop(rx);
    timeout(Duration::from_secs(2), peer)
        .await
        .expect("cancel must close the diagnostic child tunnel")
        .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let diag_supervisor = supervisor.clone();
    let second = tokio::spawn(async move {
        diag_supervisor
            .diagnostics("proxy", vec!["fast".into()], tx)
            .await
    });
    timeout(Duration::from_secs(3), async {
        while let Some(event) = rx.recv().await {
            if matches!(event, Event::Done) {
                break;
            }
        }
    })
    .await
    .unwrap();
    second.await.unwrap().unwrap();
    quick.await.unwrap();
    supervisor.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
}
#[tokio::test]
#[ignore = "requires freshly built core binaries"]
async fn live_stopped_subscription_update_keeps_manager_responsive() {
    use astra_ipc::management::config::ManagerConfig;
    use astra_ipc::management::v2::{Query, Request, RequestBody, ResponseBody};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let temp = Temp::new();
    let home = temp.0.join("state");
    let bin = test_binaries();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let fake = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        tx.send(()).unwrap();
        sleep(Duration::from_millis(300)).await;
        let body = "proxies: [{name: fetched, type: http, server: 127.0.0.1, port: 1234}]";
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let source = temp.0.join("proxy.toml");
    // Exercise a stopped instance with an unmigrated profile on disk.
    let text = format!("socks5_listen='127.0.0.1:1080'\n[subscription]\nurl='http://{address}/sub'\nproxy='DIRECT'\n");
    fs::write(&source, &text).unwrap();
    fs::write(
        temp.0.join("proxy.routing.toml"),
        "default_action='direct'\n",
    )
    .unwrap();
    let service = crate::agent::AgentService::new(ManagerConfig {
        state_dir: home.clone(),
        config_dir: home.join("config"),
        bin_dir: bin,
        ..Default::default()
    })
    .unwrap();
    let task = service.start_native().await.unwrap();
    let supervisor = service.supervisor().unwrap().clone();
    supervisor
        .execute(SupervisorCommand::Add(SupervisedInstance {
            name: "proxy".into(),
            kind: CoreKind::Core,
            config: source.clone(),
        }))
        .await
        .unwrap();
    let update_supervisor = supervisor.clone();
    let update = tokio::spawn(async move {
        update_supervisor
            .execute(SupervisorCommand::UpdateSubscriptions("proxy".into()))
            .await
    });
    timeout(Duration::from_secs(5), rx).await.unwrap().unwrap();
    let rows = timeout(Duration::from_millis(200), supervisor.list())
        .await
        .unwrap()
        .unwrap();
    assert!(rows[0].pid.is_none());
    assert_eq!(rows[0].instance.name, "proxy");
    let query_rows = timeout(
        Duration::from_millis(200),
        service.handle(Request::new(
            "instances",
            RequestBody::Query(Query::Instances),
        )),
    )
    .await
    .unwrap();
    assert!(matches!(
        query_rows.result,
        Ok(ResponseBody::Instances(ref listed)) if listed.len() == 1 && listed[0].name == "proxy"
    ));

    let SupervisorResult::Done(update_text) = update.await.unwrap().unwrap() else {
        panic!("expected Done from subscription update");
    };
    assert!(update_text.contains("Updated 1"), "{update_text}");
    let refresh_log =
        fs::read_to_string(astra_platform::log_sessions::current(&home, "proxy").unwrap()).unwrap();
    for expected in [
        "subscription update started",
        "subscription converted",
        "nodes=1",
        "subscription refresh finished",
    ] {
        assert!(refresh_log.contains(expected), "{refresh_log}");
    }
    let nodes = supervisor.subscription_nodes("proxy").await.unwrap();
    assert!(serde_json::to_string(&nodes).unwrap().contains("fetched"));
    assert_eq!(fs::read_to_string(home.join("backups/proxy.toml.bak")).unwrap(), text);
    let migrated_node_file = temp.0.join("proxy.__legacy__.nodes.toml");
    assert!(fs::read_to_string(&migrated_node_file).unwrap().contains("fetched"));
    supervisor.shutdown().await.unwrap();
    fake.await.unwrap();
    task.await.unwrap().unwrap();
}
#[tokio::test]
#[ignore = "requires freshly built core binaries"]
async fn live_diagnostics_use_running_snapshot_keep_manager_responsive_and_cancel_child() {
    use astra_ipc::management::config::ManagerConfig;
    use tokio::io::AsyncReadExt;
    let temp = Temp::new();
    let home = temp.0.join("state");
    let bin = test_binaries();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = listener.local_addr().unwrap();
    let (accepted_tx, mut accepted_rx) = tokio::sync::mpsc::channel(2);
    let fake = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut greeting = [0; 3];
            stream.read_exact(&mut greeting).await.unwrap();
            accepted_tx.send(()).await.unwrap();
            assert!(stream.read_u8().await.is_err()); // timeout/cancel closes the outbound.
        }
    });
    let source = temp.0.join("proxy.toml");
    let inbound = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = inbound.local_addr().unwrap();
    drop(inbound);
    fs::write(&source, format!("socks5_listen='{address}'\n[[outbounds]]\nkind='socks5'\ntag='edge'\nserver='{upstream}'\n")).unwrap();
    fs::write(
        temp.0.join("proxy.routing.toml"),
        "default_action='proxy:edge'\n",
    )
    .unwrap();
    let service = crate::agent::AgentService::new(ManagerConfig {
        state_dir: home.clone(),
        config_dir: home.join("config"),
        bin_dir: bin,
        ..Default::default()
    })
    .unwrap();
    let task = service.start_native().await.unwrap();
    let supervisor = service.supervisor().unwrap().clone();
    supervisor
        .execute(SupervisorCommand::Add(SupervisedInstance {
            name: "proxy".into(),
            kind: CoreKind::Core,
            config: source.clone(),
        }))
        .await
        .unwrap();
    supervisor
        .execute(SupervisorCommand::Start("proxy".into()))
        .await
        .unwrap();
    let reloaded = fs::read_to_string(&source)
        .unwrap()
        .replace("tag='edge'", "tag='live-edge'");
    fs::write(&source, reloaded).unwrap();
    // Reload the core directly, bypassing the manager's cached configuration.
    control::request(&home.join("proxy.sock"), Command::Reload { path: None })
        .await
        .unwrap();
    fs::write(
        &source,
        "invalid modified file; running core must still be used",
    )
    .unwrap();
    let targets = supervisor.diagnostic_targets("proxy").await.unwrap();
    assert_eq!(targets, ["DIRECT", "live-edge", "PROXY"]);
    assert!(
        accepted_rx.try_recv().is_err(),
        "Listing nodes must not start probes"
    );
    let first_supervisor = supervisor.clone();
    let first = tokio::spawn(async move {
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        first_supervisor
            .diagnostics("proxy", vec!["live-edge".into()], tx)
            .await
    });
    timeout(Duration::from_secs(5), accepted_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let rows = timeout(Duration::from_secs(1), supervisor.list())
        .await
        .unwrap()
        .unwrap();
    assert!(rows[0].pid.is_some());
    let report = timeout(Duration::from_secs(12), first)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(report.running_config);
    assert_eq!(report.probes.len(), 1);
    assert_eq!(report.probes[0].outbound, "live-edge");
    assert!(!report.probes[0].direct);
    assert!(report.probes[0].ip.is_none());
    assert!(report.probes[0].error.is_some());
    let second_supervisor = supervisor.clone();
    let second = tokio::spawn(async move {
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        second_supervisor
            .diagnostics("proxy", vec!["live-edge".into()], tx)
            .await
    });
    timeout(Duration::from_secs(5), accepted_rx.recv())
        .await
        .unwrap()
        .unwrap();
    second.abort();
    assert!(second.await.unwrap_err().is_cancelled());
    timeout(Duration::from_secs(3), fake)
        .await
        .expect("cancelling the diagnostic call must close the child's outbound connection")
        .unwrap();
    supervisor.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
}
#[tokio::test]
async fn each_core_start_gets_its_own_log_session() {
    let temp = Temp::new();
    let manager = Manager::load(temp.0.clone(), PathBuf::from("/unused"))
        .await
        .unwrap();
    let initial = manager.new_log("core").unwrap();
    fs::write(&initial, b"before sessions\n").unwrap();
    let first = manager.new_log("core").unwrap();
    let second = manager.new_log("core").unwrap();
    assert_ne!(initial, first);
    assert_ne!(first, second);
    assert_eq!(manager.log("core").unwrap(), second);
    let sessions = astra_platform::log_sessions::list(&temp.0, "core");
    assert_eq!(sessions.len(), 3);
    // Empty new sessions do not hide the last output from startup errors.
    assert_eq!(manager.tail("core", 2048), "before sessions");
    fs::write(&second, b"core failed to bind\n").unwrap();
    assert_eq!(manager.tail("core", 2048), "core failed to bind");
}
#[tokio::test]
async fn auto_start_summary_requires_an_explicit_top_level_boolean_in_readable_toml() {
    let temp = Temp::new();
    let manager = Manager::load(temp.0.clone(), PathBuf::from("/unused"))
        .await
        .unwrap();
    let instance = SupervisedInstance {
        name: "configured".into(),
        kind: CoreKind::Core,
        config: temp.0.join("configured.toml"),
    };
    for (text, expected, unavailable) in [
        ("auto_start = true\n", true, false),
        ("auto_start = false\n", false, false),
        ("# no opt-in\n", false, false),
        ("auto_start = 'true'\n", false, false),
        ("auto_start = 1\n", false, false),
        ("auto_start = [true]\n", false, false),
        ("[nested]\nauto_start = true\n", false, false),
        ("auto_start=true\n[tun]\nauto_interface=true\n", true, false),
        (
            "auto_start=true\n[tun]\nauto_interface='bad'\n",
            false,
            true,
        ),
        ("auto_start = true\ninvalid = [\n", false, true),
    ] {
        fs::write(&instance.config, text).unwrap();
        let details = manager.details(&instance);
        assert_eq!(details.auto_start, expected, "{text}");
        assert_eq!(details.config_unavailable, unavailable, "{text}");
        assert_eq!(
            read_config_auto_start(&instance.config, instance.kind).ok(),
            (!unavailable).then_some(expected),
            "{text}"
        );
    }
    fs::remove_file(&instance.config).unwrap();
    let details = manager.details(&instance);
    assert!(!details.auto_start);
    assert!(details.config_unavailable);
    assert!(!instance.config.exists());
}

#[tokio::test]
async fn instance_summary_contains_endpoints_modes_tags_and_no_credentials() {
    let temp = Temp::new();
    let config = temp.0.join("proxy.toml");
    fs::write(&config, "http_listen='127.0.0.1:8080'\n[tun]\nname='Astra'\n[[outbounds]]\ntag='edge'\nkind='socks5'\nserver='127.0.0.1:1080'\npassword='do-not-expose'\n").unwrap();
    let manager = Manager::load(temp.0.clone(), PathBuf::from("/unused"))
        .await
        .unwrap();
    let instance = SupervisedInstance {
        name: "proxy".into(),
        kind: CoreKind::Core,
        config,
    };
    let details = manager.details(&instance);
    assert_eq!(details.modes, ["Rules"]);
    assert_eq!(details.listeners, ["HTTP 127.0.0.1:8080"]);
    assert_eq!(details.outbounds, ["edge", "PROXY [select]"]);
    assert_eq!(details.outbound_count, 2);
    assert!(!serde_json::to_string(&details)
        .unwrap()
        .contains("do-not-expose"));
    fs::write(&instance.config, "socks5_listen='127.0.0.1:1080'\n").unwrap();
    fs::write(
        astra_model::config::routing::routing_path_for(&instance.config),
        "default_action='direct'\n[[rules]]\nkind='port'\nvalue='25'\naction='block'\n",
    )
    .unwrap();
    let rules_details = manager.details(&instance);
    assert_eq!(rules_details.modes, ["Rules"]);
    assert_eq!(rules_details.rules, 1);
    let large = format!(
        "http_listen='127.0.0.1:8080'\n{}",
        format!("[[outbounds]]\ntag='{}'\n", "a".repeat(40000)).repeat(12)
    );
    fs::write(&instance.config, large).unwrap();
    let summary = manager.details(&instance);
    assert_eq!(summary.outbound_count, 13);
    assert!(
        serde_json::to_vec(&summary).unwrap().len() < 4096,
        "List metadata must stay bounded even with very long node tags"
    );
}
#[tokio::test]
#[ignore = "requires freshly built core binaries"]
async fn live_force_start_replaces_blocked_session_and_keeps_running_core() {
    let temp = Temp::new();
    let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_address = reservation.local_addr().unwrap();
    let home = temp.0.join("state");
    private_dir(&home).unwrap();
    private_dir(&home.join("processes")).unwrap();
    let mut manager = Manager::load_with_runtime(
        home.clone(),
        temp.0.join("config"),
        test_binaries(),
        Some(temp.0.join("runtime")),
    )
    .await
    .unwrap();
    let config = temp.0.join("core.toml");
    fs::write(&config, format!("mixed_listen='{proxy_address}'\n")).unwrap();
    fs::write(
        astra_model::config::routing::routing_path_for(&config),
        "default_action='direct'\n",
    )
    .unwrap();
    manager
        .insert_test_instance(SupervisedInstance {
            name: "core".into(),
            kind: CoreKind::Core,
            config,
        })
        .await
        .unwrap();
    fs::write(
        home.join("processes").join("core.json"),
        b"invalid old session",
    )
    .unwrap();
    #[cfg(windows)]
    fs::write(manager.socket("core"), b"").unwrap();
    #[cfg(unix)]
    drop(std::os::unix::net::UnixListener::bind(manager.socket("core")).unwrap());
    manager.recover_processes().await.unwrap();
    assert!(matches!(
        manager
            .execute(SupervisorCommand::Start("core".into()))
            .await
            .unwrap(),
        SupervisorResult::Start(astra_ipc::management::v2::StartOutcome::StaleSession { message })
            if message.contains("Force start")
    ));
    assert!(manager
        .execute(SupervisorCommand::StartSilent("core".into()))
        .await
        .is_err());
    drop(reservation);
    let result = manager
        .execute(SupervisorCommand::ForceStart("core".into()))
        .await;
    let first = manager.running.get("core").and_then(|run| run.child.id());
    let repeat = if result.is_ok() {
        manager
            .execute(SupervisorCommand::ForceStart("core".into()))
            .await
    } else {
        Ok(SupervisorResult::Done("not retried".into()))
    };
    let second = manager.running.get("core").and_then(|run| run.child.id());
    let record_bytes = fs::read(home.join("processes").join("core.json")).ok();
    let cleared = manager.blocked.is_empty();
    let cleanup = manager.stop_all().await;
    result.unwrap();
    repeat.unwrap();
    cleanup.unwrap();
    assert!(cleared);
    assert!(first.is_some());
    assert_eq!(
        first, second,
        "force start must reuse already managed running core"
    );
    let record: serde_json::Value = serde_json::from_slice(&record_bytes.unwrap()).unwrap();
    assert_eq!(record["version"], 1);
    assert!(record["identity"]["boot_id"]
        .as_str()
        .is_some_and(|boot| !boot.is_empty()));
}

#[test]
fn defaults_create_parents_are_private_and_preserve_existing_files() {
    let temp = Temp::new();
    let path = temp.0.join(CoreKind::Core.binary()).join("config.toml");
    assert!(ensure_config(CoreKind::Core, &path).unwrap());
    let document: toml::Value = toml::from_str(&read_config(&path).unwrap()).unwrap();
    assert!(document.get("routing").is_none());
    assert!(document.get("outbounds").is_none());
    let nodes_path = astra_model::config::nodes::nodes_path_for(&path);
    let nodes_doc: astra_model::config::nodes::NodesConfig =
        toml::from_str(&nodes::read_nodes_text(&nodes_path).unwrap()).unwrap();
    assert!(!nodes_doc.outbounds.is_empty());
    let routing_path = astra_model::config::routing::routing_path_for(&path);
    let routing: astra_model::config::routing::RoutingConfig =
        toml::from_str(&read_config(&routing_path).unwrap()).unwrap();
    assert_eq!(routing.default_action, "proxy:PROXY");
    assert!(routing.direct_local);
    assert!(routing.rules.is_empty());
    #[cfg(unix)]
    {
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&nodes_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&routing_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    fs::write(&path, "# user configuration").unwrap();
    assert!(!ensure_config(CoreKind::Core, &path).unwrap());
    assert_eq!(read_config(&path).unwrap(), "# user configuration");
    fs::write(&nodes_path, "# user nodes").unwrap();
    assert_eq!(nodes::ensure_nodes_config(&path).unwrap(), nodes_path);
    assert_eq!(nodes::read_nodes_text(&nodes_path).unwrap(), "# user nodes");
    fs::write(&routing_path, "# user routing").unwrap();
    assert_eq!(ensure_routing_config(&path).unwrap(), routing_path);
    assert_eq!(read_config(&routing_path).unwrap(), "# user routing");
}
#[test]
fn default_creation_errors_can_be_fixed_and_retried_without_overwrite() {
    let temp = Temp::new();
    let directory = temp.0.join("blocked");
    fs::write(&directory, "existing file").unwrap();
    let path = directory.join("core.toml");
    assert!(ensure_config(CoreKind::Core, &path).is_err());
    assert_eq!(fs::read_to_string(&directory).unwrap(), "existing file");
    fs::remove_file(&directory).unwrap();
    assert!(ensure_config(CoreKind::Core, &path).unwrap());
    assert!(!ensure_config(CoreKind::Core, &path).unwrap());
}

#[test]
fn atomic_save_and_private_permissions() {
    let temp = Temp::new();
    private_dir(&temp.0).unwrap();
    let path = temp.0.join("config.toml");
    atomic_write(&path, b"old").unwrap();
    atomic_write(&path, b"new").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"new");
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&temp.0).unwrap().permissions().mode() & 0o777,
        0o700
    );
}
#[tokio::test]
#[ignore = "run after cargo build --workspace"]
async fn live_core_config_streaming_and_runtime_log_level() {
    use astra_ipc::management::config::ManagerConfig;
    let temp = Temp::new();
    let home = temp.0.join("state");
    let bin = test_binaries();
    let service = crate::agent::AgentService::new(ManagerConfig {
        state_dir: home.clone(),
        config_dir: home.join("config"),
        bin_dir: bin,
        ..Default::default()
    })
    .unwrap();
    let task = service.start_native().await.unwrap();
    let supervisor = service.supervisor().unwrap().clone();
    supervisor
        .execute(SupervisorCommand::Create {
            name: "core".into(),
            kind: CoreKind::Core,
        })
        .await
        .unwrap();
    let canonical_home = fs::canonicalize(&home).unwrap();
    let rows = supervisor.list().await.unwrap();
    assert_eq!(
        rows[0].instance.config,
        canonical_home.join("config/configs/core.toml")
    );
    let mut core_config: toml::Value =
        toml::from_str(&fs::read_to_string(&rows[0].instance.config).unwrap()).unwrap();
    assert!(core_config.get("routing").is_none());
    assert!(core_config.get("rule_socket").is_none());
    let routing_config: astra_model::config::routing::RoutingConfig = toml::from_str(
        &fs::read_to_string(astra_model::config::routing::routing_path_for(
            &rows[0].instance.config,
        ))
        .unwrap(),
    )
    .unwrap();
    assert!(routing_config.rules.is_empty());
    assert!(supervisor
        .execute(SupervisorCommand::Create {
            name: "core".into(),
            kind: CoreKind::Core,
        })
        .await
        .is_err());
    assert!(supervisor.logs("core").await.is_err());
    let reserve = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let socks = reserve.local_addr().unwrap();
    core_config["socks5_listen"] = socks.to_string().into();
    fs::write(
        &rows[0].instance.config,
        toml::to_string(&core_config).unwrap(),
    )
    .unwrap();
    drop(reserve);
    supervisor
        .execute(SupervisorCommand::Start("core".into()))
        .await
        .unwrap();
    async fn until(supervisor: &crate::manager::InstanceSupervisor, needle: &str) -> String {
        timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(text) = supervisor.logs("core").await {
                    if text.contains(needle) {
                        return text;
                    }
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap()
    }
    until(&supervisor, "configuration committed").await;
    let pid = supervisor.list().await.unwrap()[0].pid;
    supervisor
        .execute(SupervisorCommand::SetLogLevel {
            name: "core".into(),
            level: LogLevel::Route,
        })
        .await
        .unwrap();
    assert_eq!(supervisor.log_level("core").await.unwrap(), LogLevel::Route);
    assert_eq!(pid, supervisor.list().await.unwrap()[0].pid);
    supervisor
        .execute(SupervisorCommand::SetLogLevel {
            name: "core".into(),
            level: LogLevel::Debug,
        })
        .await
        .unwrap();
    assert_eq!(pid, supervisor.list().await.unwrap()[0].pid);
    drop(tokio::net::TcpStream::connect(socks).await.unwrap());
    until(&supervisor, "session ended").await;
    supervisor
        .execute(SupervisorCommand::SetLogLevel {
            name: "core".into(),
            level: LogLevel::Error,
        })
        .await
        .unwrap();
    let log = astra_platform::log_sessions::current(&home, "core").unwrap();
    let previous = fs::metadata(&log).unwrap().len();
    drop(tokio::net::TcpStream::connect(socks).await.unwrap());
    sleep(Duration::from_millis(250)).await;
    assert_eq!(fs::metadata(log).unwrap().len(), previous);
    supervisor.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
    let manager = Manager::load(home.clone(), PathBuf::new()).await.unwrap();
    assert_eq!(manager.level("core"), LogLevel::Error);
    assert_eq!(
        manager.instance("core").unwrap().config,
        canonical_home.join("config/configs/core.toml")
    );
}
/// Requires freshly built core binaries; exercises the actual management IPC.
#[tokio::test]
#[ignore = "run after cargo build --workspace"]
async fn live_core_and_config_lifecycle() {
    use astra_ipc::management::config::ManagerConfig;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let temp = Temp::new();
    let home = temp.0.join("state");
    let bin = test_binaries();
    let core_path = temp.0.join("core.toml");
    let reserve = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_addr = reserve.local_addr().unwrap();
    drop(reserve);
    let core_text = format!("socks5_listen = \"{proxy_addr}\"\ndecision_cache_ttl_secs = 0\n");
    fs::write(&core_path, &core_text).unwrap();
    fs::write(
        astra_model::config::routing::routing_path_for(&core_path),
        "default_action = \"direct\"\n",
    )
    .unwrap();
    let service = crate::agent::AgentService::new(ManagerConfig {
        state_dir: home.clone(),
        config_dir: home.join("config"),
        bin_dir: bin,
        ..Default::default()
    })
    .unwrap();
    let task = service.start_native().await.unwrap();
    let supervisor = service.supervisor().unwrap().clone();
    supervisor
        .execute(SupervisorCommand::Add(SupervisedInstance {
            name: "core".into(),
            kind: CoreKind::Core,
            config: core_path.clone(),
        }))
        .await
        .unwrap();
    supervisor
        .execute(SupervisorCommand::Start("core".into()))
        .await
        .unwrap();
    let rows = supervisor.list().await.unwrap();
    assert!(rows.iter().all(|r| r.state == "Running" && r.pid.is_some()));
    let core_pid = rows
        .iter()
        .find(|row| row.instance.name == "core")
        .unwrap()
        .pid;
    supervisor
        .execute(SupervisorCommand::Start("core".into()))
        .await
        .unwrap();
    assert_eq!(
        supervisor
            .list()
            .await
            .unwrap()
            .iter()
            .find(|row| row.instance.name == "core")
            .unwrap()
            .pid,
        core_pid
    );
    assert!(supervisor
        .execute(SupervisorCommand::Remove("core".into()))
        .await
        .is_err());
    assert!(supervisor
        .save("core".into(), core_text.clone(), "invalid = [".into())
        .await
        .is_err());
    assert_eq!(fs::read_to_string(&core_path).unwrap(), core_text);
    let modified = format!("{core_text}# edited\n");
    supervisor
        .save("core".into(), core_text.clone(), modified.clone())
        .await
        .unwrap();
    assert_eq!(
        fs::read_to_string(home.join("backups/core.toml.bak")).unwrap(),
        core_text
    );
    assert!(!supervisor.list().await.unwrap()[0].changed);
    assert!(supervisor
        .save("core".into(), core_text, modified)
        .await
        .is_err());
    supervisor
        .execute(SupervisorCommand::Restart("core".into()))
        .await
        .unwrap();
    assert!(!supervisor.list().await.unwrap()[0].changed);
    // Real SOCKS5 CONNECT + echo after restarting Astra Core.
    let echo = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_port = echo.local_addr().unwrap().port();
    let echo_task = tokio::spawn(async move {
        let (mut stream, _) = echo.accept().await.unwrap();
        let mut bytes = [0; 4];
        stream.read_exact(&mut bytes).await.unwrap();
        stream.write_all(&bytes).await.unwrap();
    });
    let mut stream = tokio::net::TcpStream::connect(proxy_addr).await.unwrap();
    stream.write_all(&[5, 1, 0]).await.unwrap();
    let mut greeting = [0; 2];
    stream.read_exact(&mut greeting).await.unwrap();
    assert_eq!(greeting, [5, 0]);
    let [hi, lo] = echo_port.to_be_bytes();
    stream
        .write_all(&[5, 1, 0, 1, 127, 0, 0, 1, hi, lo])
        .await
        .unwrap();
    let mut connected = [0; 10];
    stream.read_exact(&mut connected).await.unwrap();
    assert_eq!(connected[1], 0);
    stream.write_all(b"test").await.unwrap();
    let mut bytes = [0; 4];
    stream.read_exact(&mut bytes).await.unwrap();
    assert_eq!(&bytes, b"test");
    drop(stream);
    echo_task.await.unwrap();
    supervisor
        .execute(SupervisorCommand::Add(SupervisedInstance {
            name: "conflict".into(),
            kind: CoreKind::Core,
            config: core_path,
        }))
        .await
        .unwrap();
    assert!(supervisor
        .execute(SupervisorCommand::Start("conflict".into()))
        .await
        .is_err());
    let log = supervisor.logs("conflict").await.unwrap().to_lowercase();
    assert!(
        log.contains("bind") || log.contains("address already in use"),
        "{log}"
    );
    supervisor.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
    assert!(!home.join("core.sock").exists());
    let manager = Manager::load(home, PathBuf::new()).await.unwrap();
    assert_eq!(manager.registry.instances.len(), 2);
    assert!(manager.running.is_empty());
}

#[tokio::test]
async fn clone_config_copies_routing_file_and_detects_routing_changes() {
    let temp = Temp::new();
    let dir = fs::canonicalize(&temp.0).unwrap();
    let config = dir.join("core.toml");
    let routing_path = astra_model::config::routing::routing_path_for(&config);
    let core_text = "socks5_listen = '127.0.0.1:1080'\n[[outbounds]]\ntag = 'edge'\nkind = 'socks5'\nserver = '127.0.0.1:1081'\n";
    let routing_text = "default_action = 'proxy:edge'\ndirect_local = true\n[[rules]]\nkind = 'domain_suffix'\nvalue = 'example.com'\naction = 'direct'\n";
    fs::write(&config, core_text).unwrap();
    fs::write(&routing_path, routing_text).unwrap();

    let mut manager = Manager::load(dir.join("state"), PathBuf::from("unused"))
        .await
        .unwrap();
    manager
        .insert_test_instance(SupervisedInstance {
            name: "core".into(),
            kind: CoreKind::Core,
            config: config.clone(),
        })
        .await
        .unwrap();

    let cloned = dir.join("core-copy.toml");
    manager
        .execute_clone_config("core".into(), cloned.clone())
        .await
        .unwrap();
    assert_eq!(read_config(&cloned).unwrap(), core_text);
    assert_eq!(
        read_config(&astra_model::config::routing::routing_path_for(&cloned)).unwrap(),
        routing_text
    );

    let socket = manager.socket("core");
    let control = control::Control::bind(Some(socket.clone())).unwrap();
    control::applied_with_routing(&config, core_text, Some(routing_text));
    let task = tokio::spawn(async move {
        control
            .run_with_runtime(
                |_| async { Ok(()) },
                || async { Err("no config".into()) },
                |_| async { Err("no explain".into()) },
                || async { Ok(()) },
                |_| async { Err("no runtime".into()) },
            )
            .await
    });
    let identity = control::identity(&socket).await.unwrap();
    manager
        .start_with_options(
            "core",
            Some(ManagedChild::Reattached(recovery::Reattached {
                identity,
                endpoint: socket.clone(),
            })),
            false,
            false,
        )
        .await
        .unwrap();

    let rows = manager.list().await.unwrap();
    assert!(!rows[0].changed);

    fs::write(&routing_path, "default_action = 'direct'\n").unwrap();
    let rows = manager.list().await.unwrap();
    assert!(rows[0].changed);

    manager.running.remove("core");
    control::request(&socket, Command::Stop).await.unwrap();
    let _ = task.await.unwrap();
}

#[test]
fn ensure_routing_config_adapts_default_action_to_core_config() {
    let temp = Temp::new();
    let empty_core = temp.0.join("empty.toml");
    fs::write(&empty_core, "socks5_listen = '127.0.0.1:1080'\n").unwrap();
    let empty_routing = ensure_routing_config(&empty_core).unwrap();
    assert!(read_config(&empty_routing)
        .unwrap()
        .contains("default_action = \"direct\""));

    let proxied_core = temp.0.join("proxied.toml");
    fs::write(
        &proxied_core,
        "socks5_listen = '127.0.0.1:1080'\n[[outbounds]]\ntag = 'edge'\nkind = 'socks5'\nserver = '127.0.0.1:1081'\n",
    )
    .unwrap();
    let proxied_routing = ensure_routing_config(&proxied_core).unwrap();
    assert!(read_config(&proxied_routing)
        .unwrap()
        .contains("default_action = \"proxy:PROXY\""));
}

#[tokio::test]
async fn clone_config_copies_nodes_and_cleans_up_partial_destination_on_error() {
    let temp = Temp::new();
    let dir = fs::canonicalize(&temp.0).unwrap();
    let config = dir.join("src.toml");
    let routing_path = astra_model::config::routing::routing_path_for(&config);
    let nodes_path = astra_model::config::nodes::nodes_path_for(&config);
    let core_text = "socks5_listen = '127.0.0.1:1080'\n";
    let routing_text = "default_action = 'proxy:PROXY'\n";
    let nodes_text = "[[outbounds]]\ntag = 'edge'\nkind = 'socks5'\nserver = '127.0.0.1:1081'\n";
    fs::write(&config, core_text).unwrap();
    fs::write(&routing_path, routing_text).unwrap();
    fs::write(&nodes_path, nodes_text).unwrap();

    let mut manager = Manager::load(dir.join("state"), PathBuf::from("unused"))
        .await
        .unwrap();
    manager
        .insert_test_instance(SupervisedInstance {
            name: "src".into(),
            kind: CoreKind::Core,
            config: config.clone(),
        })
        .await
        .unwrap();

    let dst = dir.join("dst.toml");
    manager
        .execute_clone_config("src".into(), dst.clone())
        .await
        .unwrap();
    assert_eq!(read_config(&dst).unwrap(), core_text);
    assert_eq!(
        read_config(&astra_model::config::routing::routing_path_for(&dst)).unwrap(),
        routing_text
    );
    assert_eq!(
        nodes::read_nodes_text(&astra_model::config::nodes::nodes_path_for(&dst)).unwrap(),
        nodes_text
    );

    // Pre-existing destination .nodes.toml triggers failure and cleans up partial dst.toml / dst.routing.toml.
    let partial = dir.join("partial.toml");
    let partial_nodes = astra_model::config::nodes::nodes_path_for(&partial);
    fs::write(&partial_nodes, "keep me").unwrap();
    assert!(manager
        .execute_clone_config("src".into(), partial.clone())
        .await
        .is_err());
    assert!(!partial.exists());
    assert!(!astra_model::config::routing::routing_path_for(&partial).exists());
    assert_eq!(fs::read_to_string(&partial_nodes).unwrap(), "keep me");
}

#[tokio::test]
async fn multi_source_outbounds_aggregate_in_details_node_tags_and_changed() {
    let temp = Temp::new();
    let dir = fs::canonicalize(&temp.0).unwrap();
    let config = dir.join("core.toml");
    let nodes_path = astra_model::config::nodes::nodes_path_for(&config);
    let ext_path = dir.join("ext.toml");
    let routing_path = astra_model::config::routing::routing_path_for(&config);

    let core_text = "socks5_listen = '127.0.0.1:1080'\nnode_files = ['ext.toml']\n\
                     [[outbounds]]\ntag = 'inline-n'\nkind = 'socks5'\nserver = '127.0.0.1:1081'\n";
    let ext_text = "[[outbounds]]\ntag = 'ext-n'\nkind = 'socks5'\nserver = '127.0.0.1:1082'\n";
    let comp_text = "[[outbounds]]\ntag = 'comp-n'\nkind = 'socks5'\nserver = '127.0.0.1:1083'\n";
    let routing_text = "default_action = 'proxy:PROXY'\n";

    fs::write(&config, core_text).unwrap();
    fs::write(&ext_path, ext_text).unwrap();
    fs::write(&nodes_path, comp_text).unwrap();
    fs::write(&routing_path, routing_text).unwrap();

    let mut manager = Manager::load(dir.join("state"), PathBuf::from("unused"))
        .await
        .unwrap();
    let instance = SupervisedInstance {
        name: "core".into(),
        kind: CoreKind::Core,
        config: config.clone(),
    };
    manager.insert_test_instance(instance.clone()).await.unwrap();

    let tags = manager.node_tags("core").unwrap();
    assert!(tags.contains(&"ext-n".into()));
    assert!(tags.contains(&"comp-n".into()));
    assert!(tags.contains(&"inline-n".into()));
    assert!(tags.contains(&"PROXY".into()));

    let details = manager.details(&instance);
    assert_eq!(details.outbound_count, 4);
    assert_eq!(
        details.outbounds,
        ["ext-n", "comp-n", "inline-n", "PROXY [select]"]
    );

    // Prefer live ConfigSnapshot in node_tags_with_snapshot.
    let snapshot = astra_model::control::ConfigSnapshot {
        api_version: astra_ipc::API_VERSION,
        pid: 1,
        path: config.clone(),
        text: "socks5_listen = '127.0.0.1:1080'\n".into(),
        routing_text: Some(routing_text.into()),
        node_files: vec![astra_model::control::ConfigFileSnapshot {
            path: nodes_path.clone(),
            text: "[[outbounds]]\ntag = 'live-only'\nkind = 'socks5'\nserver = '127.0.0.1:1084'\n"
                .into(),
        }],
    };
    let live_tags = manager
        .node_tags_with_snapshot("core", Some(&snapshot))
        .unwrap();
    assert_eq!(live_tags, ["PROXY", "live-only"]);
}

#[cfg(unix)]
#[tokio::test]
async fn save_nodes_and_save_bundle_roll_back_on_reload_failure_including_new_files() {
    use astra_ipc::management::v2::{BundleFileWrite, FileScope, SaveState};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let temp = Temp::new();
    let dir = fs::canonicalize(&temp.0).unwrap();
    let bin_dir = dir.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let mock_core = bin_dir.join(astra_platform::platform::executable("astra-core"));
    fs::write(&mock_core, "#!/bin/sh\ncat >/dev/null\nexit 0\n").unwrap();
    fs::set_permissions(&mock_core, fs::Permissions::from_mode(0o700)).unwrap();

    let config = dir.join("core.toml");
    let routing_path = astra_model::config::routing::routing_path_for(&config);
    let nodes_path = astra_model::config::nodes::nodes_path_for(&config);
    let core_text = "socks5_listen = '127.0.0.1:1080'\n";
    let routing_text = "default_action = 'direct'\n";
    fs::write(&config, core_text).unwrap();
    fs::write(&routing_path, routing_text).unwrap();

    let mut manager = Manager::load_with_runtime(
        dir.join("state"),
        dir.clone(),
        bin_dir,
        Some(dir.join("runtime")),
    )
    .await
    .unwrap();
    manager
        .insert_test_instance(SupervisedInstance {
            name: "core".into(),
            kind: CoreKind::Core,
            config: config.clone(),
        })
        .await
        .unwrap();

    let socket = manager.socket("core");
    let control = control::Control::bind(Some(socket.clone())).unwrap();
    control::applied_bundle(&config, core_text, &[], Some(routing_text));
    let reload_calls = std::sync::Arc::new(AtomicUsize::new(0));
    let reload_counter = reload_calls.clone();
    let task = tokio::spawn(async move {
        control
            .run_with_runtime(
                move |_| {
                    let count = reload_counter.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if count % 2 == 0 {
                            Err("simulated reload failure".into())
                        } else {
                            Ok(())
                        }
                    }
                },
                || async { Err("no snapshot".into()) },
                |_| async { Err("no explain".into()) },
                || async { Ok(()) },
                |_| async { Err("no runtime".into()) },
            )
            .await
    });
    let identity = control::identity(&socket).await.unwrap();
    manager
        .start_with_options(
            "core",
            Some(ManagedChild::Reattached(recovery::Reattached {
                identity,
                endpoint: socket.clone(),
            })),
            false,
            false,
        )
        .await
        .unwrap();

    // 1. SaveNodes with original: None removes newly created file on reload failure.
    let err = manager
        .save_nodes(
            "core".into(),
            None,
            None,
            "[[outbounds]]\ntag = 'new'\nkind = 'socks5'\nserver = '127.0.0.1:1081'\n".into(),
        )
        .await
        .unwrap_err();
    let failure = err.downcast_ref::<crate::save::SaveFailure>().unwrap();
    assert!(matches!(failure.outcome.state, SaveState::Restored));
    assert!(!nodes_path.exists(), "new nodes file must be deleted on rollback");

    // 2. SaveBundle restores modified files and removes newly created file on reload failure.
    let next_core = "socks5_listen = '127.0.0.1:1081'\n";
    let next_routing = "default_action = 'proxy:PROXY'\n";
    let next_nodes = "[[outbounds]]\ntag = 'n1'\nkind = 'socks5'\nserver = '127.0.0.1:1082'\n";
    let err = manager
        .save_bundle(
            "core".into(),
            vec![
                BundleFileWrite {
                    scope: FileScope::Config,
                    path: None,
                    original: Some(core_text.into()),
                    text: next_core.into(),
                },
                BundleFileWrite {
                    scope: FileScope::Routing,
                    path: None,
                    original: Some(routing_text.into()),
                    text: next_routing.into(),
                },
                BundleFileWrite {
                    scope: FileScope::Nodes,
                    path: None,
                    original: None,
                    text: next_nodes.into(),
                },
            ],
        )
        .await
        .unwrap_err();
    let failure = err.downcast_ref::<crate::save::SaveFailure>().unwrap();
    assert!(matches!(failure.outcome.state, SaveState::Restored));
    assert_eq!(fs::read_to_string(&config).unwrap(), core_text);
    assert_eq!(fs::read_to_string(&routing_path).unwrap(), routing_text);
    assert!(!nodes_path.exists(), "new bundle nodes file must be deleted on rollback");

    manager.running.remove("core");
    control::request(&socket, Command::Stop).await.unwrap();
    let _ = task.await.unwrap();
}

#[tokio::test]
async fn node_sources_auto_migrates_legacy_subscriptions_preserving_overlay_and_backup() {
    use astra_model::config::{
        protocol::OutboundConfig,
        subscription::{SubscriptionOverlay, SubscriptionOverlayCache},
    };
    let temp = Temp::new();
    let dir = fs::canonicalize(&temp.0).unwrap();
    let state_dir = dir.join("state");
    let config_dir = dir.join("config");
    let runtime_dir = dir.join("runtime");
    fs::create_dir_all(&config_dir).unwrap();

    let core_path = config_dir.join("core.toml");
    let original_core = "\
# keep user comment
socks5_listen = '127.0.0.1:1080'

[subscriptions.hk]
url = 'https://example.com/hk'
proxy = 'DIRECT'

[subscriptions.us]
url = 'https://example.com/us'
proxy = 'DIRECT'

[proxy_groups.hk]
subscription = 'hk'
mode = 'select'

[proxy_groups.PROXY]
mode = 'select'
members = ['hk', 'us']
";
    fs::write(&core_path, original_core).unwrap();
    fs::write(
        astra_model::config::routing::routing_path_for(&core_path),
        "default_action = 'proxy:PROXY'\n",
    )
    .unwrap();

    let cache = SubscriptionOverlayCache::new(std::collections::BTreeMap::from([
        (
            "hk".into(),
            SubscriptionOverlay {
                url: "https://example.com/hk".into(),
                outbounds: vec![OutboundConfig::Socks5 {
                    tag: "hk-cached".into(),
                    dialer_proxy: None,
                    server: "127.0.0.1:2001".into(),
                    username: None,
                    password: None,
                }],
                managed_nodes: vec!["hk-cached".into()],
                ..Default::default()
            },
        ),
        (
            "us".into(),
            SubscriptionOverlay {
                url: "https://example.com/us".into(),
                outbounds: vec![OutboundConfig::Socks5 {
                    tag: "us-cached".into(),
                    dialer_proxy: None,
                    server: "127.0.0.1:2002".into(),
                    username: None,
                    password: None,
                }],
                managed_nodes: vec!["us-cached".into()],
                ..Default::default()
            },
        ),
    ]));
    let cache_path =
        astra_platform::storage::runtime_path_in(&runtime_dir, &core_path, "subscriptions")
            .unwrap();
    astra_platform::storage::write_json(&cache_path, &cache).unwrap();

    let mut manager = Manager::load_with_runtime(
        state_dir.clone(),
        config_dir.clone(),
        PathBuf::from("unused"),
        Some(runtime_dir.clone()),
    )
    .await
    .unwrap();
    manager
        .insert_test_instance(SupervisedInstance {
            name: "core".into(),
            kind: CoreKind::Core,
            config: core_path.clone(),
        })
        .await
        .unwrap();

    let sources = manager.node_sources("core").unwrap();
    assert_eq!(sources.len(), 3);
    assert_eq!(sources[0].relative_or_name, "core.nodes.toml");
    assert_eq!(sources[0].subscription_url, None);

    assert_eq!(sources[1].relative_or_name, "core.hk.nodes.toml");
    assert_eq!(
        sources[1].subscription_url.as_deref(),
        Some("https://example.com/hk")
    );
    assert_eq!(sources[1].outbound_count, 1);

    assert_eq!(sources[2].relative_or_name, "core.us.nodes.toml");
    assert_eq!(
        sources[2].subscription_url.as_deref(),
        Some("https://example.com/us")
    );
    assert_eq!(sources[2].outbound_count, 1);

    // Backup preserved exact pre-migration core.toml.
    assert_eq!(
        fs::read_to_string(state_dir.join("backups/core.toml.bak")).unwrap(),
        original_core
    );

    // Updated core.toml removed [subscriptions], kept [proxy_groups.PROXY], and declared node_files.
    let migrated_core = fs::read_to_string(&core_path).unwrap();
    assert!(!migrated_core.contains("[subscriptions"));
    assert!(migrated_core.contains("core.hk.nodes.toml"));
    assert!(migrated_core.contains("core.us.nodes.toml"));
    assert!(migrated_core.contains("[proxy_groups.PROXY]"));
    assert!(!migrated_core.contains("[proxy_groups.hk]"));

    let hk_nodes = astra_model::config::nodes::validate_nodes_text(
        &fs::read_to_string(config_dir.join("core.hk.nodes.toml")).unwrap(),
    )
    .unwrap();
    assert_eq!(hk_nodes.outbounds[0].tag(), "hk-cached");
    assert_eq!(hk_nodes.proxy_groups["hk"].members, vec!["hk-cached"]);

    // Merged validation succeeds across migrated files and subscription_view reads them.
    let core_effective = read_effective_config(&core_path, CoreKind::Core).unwrap();
    nodes::validate_merged_bundle_in_memory(&core_path, &core_effective, None).unwrap();
    let view = crate::subscription_view::read_in(&runtime_dir, &core_path).unwrap();
    assert_eq!(view["hk"].tags, ["hk-cached"]);
    assert_eq!(view["us"].tags, ["us-cached"]);

    // Read-only core.toml skips auto-migration cleanly without failing node_sources.
    let ro_core = config_dir.join("ro.toml");
    let ro_text = "socks5_listen = '127.0.0.1:1081'\n[subscriptions.ro]\nurl = 'https://example.com/ro'\n";
    fs::write(&ro_core, ro_text).unwrap();
    let mut perms = fs::metadata(&ro_core).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro_core, perms).unwrap();
    manager
        .insert_test_instance(SupervisedInstance {
            name: "ro".into(),
            kind: CoreKind::Core,
            config: ro_core.clone(),
        })
        .await
        .unwrap();
    let ro_sources = manager.node_sources("ro").unwrap();
    assert_eq!(ro_sources.len(), 1);
    assert_eq!(fs::read_to_string(&ro_core).unwrap(), ro_text);
    let mut perms = fs::metadata(&ro_core).unwrap().permissions();
    perms.set_readonly(false);
    let _ = fs::set_permissions(&ro_core, perms);
}

#[tokio::test]
async fn validation_respects_nodes_config_proxy_groups_and_subscription() {
    let temp = Temp::new();
    let dir = fs::canonicalize(&temp.0).unwrap();
    let core_path = dir.join("core.toml");
    let hk_path = dir.join("core.hk.nodes.toml");
    let comp_path = astra_model::config::nodes::nodes_path_for(&core_path);

    let core_text = "\
socks5_listen = '127.0.0.1:1080'
node_files = ['core.hk.nodes.toml']

[proxy_groups.PROXY]
mode = 'select'
members = ['hk', 'AUTO']
";
    let hk_text = "\
[subscription]
url = 'https://example.com/hk'
proxy = 'DIRECT'

[[outbounds]]
tag = 'hk-1'
kind = 'socks5'
server = '127.0.0.1:2001'
";
    let comp_text = "\
[proxy_groups.AUTO]
mode = 'auto'
members = ['hk-1', 'local-1']

[[outbounds]]
tag = 'local-1'
kind = 'socks5'
server = '127.0.0.1:2002'
";
    fs::write(&core_path, core_text).unwrap();
    fs::write(&hk_path, hk_text).unwrap();
    fs::write(&comp_path, comp_text).unwrap();

    nodes::validate_merged_bundle_in_memory(&core_path, core_text, None).unwrap();

    let mut manager = Manager::load(dir.join("state"), PathBuf::from("unused"))
        .await
        .unwrap();
    let instance = SupervisedInstance {
        name: "core".into(),
        kind: CoreKind::Core,
        config: core_path.clone(),
    };
    manager.insert_test_instance(instance.clone()).await.unwrap();
    let tags = manager.node_tags("core").unwrap();
    assert!(tags.contains(&"hk".into()), "{tags:?}");
    assert!(tags.contains(&"AUTO".into()), "{tags:?}");
    assert!(tags.contains(&"hk-1".into()), "{tags:?}");
    assert!(tags.contains(&"local-1".into()), "{tags:?}");
    let details = manager.details(&instance);
    assert!(details.outbounds.iter().any(|item| item == "AUTO [url-test]"), "{:?}", details.outbounds);
    assert!(details.outbounds.iter().any(|item| item == "hk [select]"), "{:?}", details.outbounds);

    // Conflicting non-PROXY group in companion vs external node file must fail validation.
    let conflicting_hk = "\
[proxy_groups.AUTO]
mode = 'select'
members = ['hk-1']

[[outbounds]]
tag = 'hk-1'
kind = 'socks5'
server = '127.0.0.1:2001'
";
    let snapshots = nodes::overlay_bundle_node_snapshots(
        &core_path,
        core_text,
        &[(hk_path.clone(), conflicting_hk.into())],
    )
    .unwrap();
    let err = nodes::validate_merged_bundle_in_memory(&core_path, core_text, Some(&snapshots))
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("conflicting proxy group `AUTO`"),
        "{err:#}"
    );
}

#[tokio::test]
async fn execute_update_subscriptions_supports_node_file_subscriptions_only() {
    let temp = Temp::new();
    let dir = fs::canonicalize(&temp.0).unwrap();
    let core_path = dir.join("core.toml");
    let sub_path = dir.join("core.hk.nodes.toml");
    let routing_path = astra_model::config::routing::routing_path_for(&core_path);

    let core_text = "socks5_listen = '127.0.0.1:1080'\nnode_files = ['core.hk.nodes.toml']\n";
    let sub_text = "[subscription]\nurl = 'https://example.com/hk'\nproxy = 'DIRECT'\n";
    let routing_text = "default_action = 'direct'\n";
    fs::write(&core_path, core_text).unwrap();
    fs::write(&sub_path, sub_text).unwrap();
    fs::write(&routing_path, routing_text).unwrap();

    let mut manager = Manager::load_with_runtime(
        dir.join("state"),
        dir.clone(),
        dir.join("bin"),
        Some(dir.join("runtime")),
    )
    .await
    .unwrap();
    manager
        .insert_test_instance(SupervisedInstance {
            name: "core".into(),
            kind: CoreKind::Core,
            config: core_path.clone(),
        })
        .await
        .unwrap();

    let socket = manager.socket("core");
    let control = control::Control::bind(Some(socket.clone())).unwrap();
    let update_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed_hits = update_hits.clone();
    let task = tokio::spawn(async move {
        control
            .run_with_runtime(
                |_| async { Ok(()) },
                || async { Err("no snapshot".into()) },
                |_| async { Err("no explain".into()) },
                move || {
                    observed_hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    async { Ok(()) }
                },
                |_| async { Err("no runtime".into()) },
            )
            .await
    });
    let identity = control::identity(&socket).await.unwrap();
    manager
        .start_with_options(
            "core",
            Some(ManagedChild::Reattached(recovery::Reattached {
                identity,
                endpoint: socket.clone(),
            })),
            false,
            false,
        )
        .await
        .unwrap();

    let reply = manager
        .execute_update_subscriptions("core".into())
        .await
        .unwrap();
    assert_eq!(reply, "Subscription update scheduled");
    assert_eq!(update_hits.load(std::sync::atomic::Ordering::SeqCst), 1);

    manager.running.remove("core");
    control::request(&socket, Command::Stop).await.unwrap();
    let _ = task.await.unwrap();
}
