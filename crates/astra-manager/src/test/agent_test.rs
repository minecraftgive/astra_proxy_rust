use super::*;

#[cfg(windows)]
#[tokio::test]
async fn local_enable_tun_executes_runtime_command_and_returns_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let agent = AgentService::new(ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().join("bin"),
        ..Default::default()
    })
    .unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let (client, actor) = crate::manager::InstanceSupervisor::with_test_actor(
        root.path().join("actor"),
        move |command, allow_uac| {
            let SupervisorCommand::Runtime {
                name,
                command: astra_model::runtime::Command::Tun(true),
                expected_pid,
            } = command
            else {
                anyhow::bail!("unexpected actor action");
            };
            recorded
                .lock()
                .unwrap()
                .push((name.clone(), expected_pid, allow_uac));
            if name == "missing-service" {
                anyhow::bail!("Windows privilege service is not registered");
            }
            Ok(SupervisorResult::Runtime(astra_model::runtime::Snapshot {
                pid: 456,
                tun: true,
                ..Default::default()
            }))
        },
    )
    .await
    .unwrap();
    assert!(agent.native.set(client).is_ok());

    let local = Request::new(
        "local-tun",
        RequestBody::Local(LocalCommand::EnableTun {
            instance: "proxy".into(),
            expected_pid: Some(123),
        }),
    );
    let response = agent.handle(local).await;
    let ResponseBody::Local(snapshot) = response.result.unwrap() else {
        panic!("expected local runtime snapshot");
    };
    assert_eq!(snapshot["pid"], 456);
    assert_eq!(snapshot["tun"], true);
    assert_eq!(*seen.lock().unwrap(), vec![("proxy".into(), Some(123), true)]);
    drop(agent);
    tokio::time::timeout(std::time::Duration::from_secs(1), actor)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn remote_instance_metadata_refreshes_per_config_auto_start_for_every_core_kind() {
    let root = tempfile::tempdir().unwrap();
    let config = ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().into(),
        runtime_dir: Some(root.path().join("runtime")),
        ..Default::default()
    };
    let agent = AgentService::new(config.clone()).unwrap();
    let core_path = config.config_dir.join("core.toml");
    std::fs::create_dir_all(&config.config_dir).unwrap();
    std::fs::write(&core_path, "auto_start = true\n").unwrap();
    agent
        .registry
        .add_instance(crate::registry::StoredInstance {
            name: "core".into(),
            kind: astra_model::CoreKind::Core,
            config: core_path.clone(),
            log_level: Default::default(),
        })
        .unwrap();
    let native = agent.start_native().await.unwrap();
    let server_path = config.config_dir.join("server.toml");
    std::fs::write(&server_path, "auto_start = true\n").unwrap();
    agent.registry.add_server("server", &server_path).unwrap();
    let paths = vec![core_path, server_path];

    for (text, expected, unavailable) in [
        (Some("auto_start = true\n"), true, false),
        (Some("auto_start = false\n"), false, false),
        (Some("# no opt-in\n"), false, false),
        (Some("auto_start = 'true'\n"), false, false),
        (Some("[nested]\nauto_start = true\n"), false, false),
        (Some("auto_start = true\ninvalid = [\n"), false, true),
        (None, false, true),
    ] {
        for path in &paths {
            if let Some(text) = text {
                std::fs::write(path, text).unwrap();
            } else {
                std::fs::remove_file(path).unwrap();
            }
        }
        let response = agent
            .handle(Request::new(
                "instances",
                RequestBody::Query(Query::Instances),
            ))
            .await;
        // Controllers and Web clients receive the same v2 JSON envelope.
        let json = serde_json::to_vec(&response).unwrap();
        let response: Response = serde_json::from_slice(&json).unwrap();
        let ResponseBody::Instances(rows) = response.result.unwrap() else {
            panic!("Expected instance list");
        };
        assert_eq!(rows.len(), 2);
        for row in rows {
            let details = row.details.unwrap();
            assert_eq!(details.auto_start, expected, "{}: {text:?}", row.name);
            assert_eq!(
                details.config_unavailable, unavailable,
                "{}: {text:?}",
                row.name
            );
            assert!(row.pid.is_none());
        }
    }
    agent.supervisor().unwrap().shutdown().await.unwrap();
    native.await.unwrap().unwrap();
}

#[tokio::test]
async fn instances_query_resolves_uuids_and_start_exposes_config_and_socket_details() {
    let root = tempfile::tempdir().unwrap();
    let config = ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().into(),
        runtime_dir: Some(root.path().join("runtime")),
        ..Default::default()
    };
    let agent = AgentService::new(config.clone()).unwrap();
    let missing_core_path = config.config_dir.join("core-missing.toml");
    let silent_missing_path = config.config_dir.join("core-silent-missing.toml");
    std::fs::create_dir_all(&config.config_dir).unwrap();
    for (name, path) in [
        ("core-missing", &missing_core_path),
        ("core-silent", &silent_missing_path),
    ] {
        agent
            .registry
            .add_instance(crate::registry::StoredInstance {
                name: name.into(),
                kind: astra_model::CoreKind::Core,
                config: path.clone(),
                log_level: Default::default(),
            })
            .unwrap();
    }
    let native = agent.start_native().await.unwrap();
    let server_path = config.config_dir.join("server-monitor.toml");
    std::fs::write(&server_path, "# server fixture").unwrap();
    agent
        .registry
        .add_server("server-monitor", &server_path)
        .unwrap();
    let instances = agent.instances().await.unwrap();
    assert_eq!(instances.len(), 3);
    for instance in &instances {
        assert_ne!(
            instance.id, instance.name,
            "Fixture must exercise durable UUID addressing"
        );
        let details = instance.details.as_ref().unwrap();
        let expected_socket = if instance.kind == CoreKind::Server {
            config
                .state_dir
                .join(format!("server-{}.sock", instance.name))
        } else {
            config.state_dir.join(format!("{}.sock", instance.name))
        };
        assert_eq!(details.control_socket.as_ref(), Some(&expected_socket));
        assert_eq!(details.boot_id, None);
    }

    let core_id = instances
        .iter()
        .find(|i| i.name == "core-missing")
        .unwrap()
        .id
        .clone();
    let silent_id = instances
        .iter()
        .find(|i| i.name == "core-silent")
        .unwrap()
        .id
        .clone();

    let start_response = agent
        .handle(Request::new(
            "start-missing",
            RequestBody::Execute {
                operation_id: "start-missing".into(),
                command: Command::Start {
                    instance: core_id.clone(),
                },
            },
        ))
        .await;
    let ResponseBody::StartOutcome(StartOutcome::ConfigRegenerated(doc)) =
        start_response.result.unwrap()
    else {
        panic!("expected ConfigRegenerated start outcome");
    };
    assert_eq!(doc.instance, core_id);
    assert_eq!(doc.kind, CoreKind::Core);
    assert_eq!(doc.path, std::fs::canonicalize(&missing_core_path).unwrap());
    assert!(!doc.text.is_empty());
    assert!(!doc.revision.is_empty());
    assert!(missing_core_path.exists());

    let silent_response = agent
        .handle(Request::new(
            "silent-missing",
            RequestBody::Execute {
                operation_id: "silent-missing".into(),
                command: Command::StartSilent {
                    instance: silent_id,
                },
            },
        ))
        .await;
    assert!(silent_response.result.is_err());
    assert!(!silent_missing_path.exists());

    agent.supervisor().unwrap().shutdown().await.unwrap();
    native.await.unwrap().unwrap();
}

#[tokio::test]
async fn failed_final_checkpoint_is_queryable_as_unknown_and_never_replayed() {
    let root = tempfile::tempdir().unwrap();
    let config = ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().into(),
        ..Default::default()
    };
    let agent = AgentService::new(config.clone()).unwrap();
    let command = Command::Shutdown;
    let fingerprint = registry::revision(&serde_json::to_string(&command).unwrap());
    agent.registry.begin("once", &fingerprint).unwrap();
    agent
        .registry
        .fail_finish_for_test(Some("once"), "injected persistence failure");
    let result = Ok(ResponseBody::Done {
        message: "side effect completed".into(),
    });
    assert!(agent
        .finish_operation("once", &result)
        .unwrap_err()
        .to_string()
        .contains("outcome unknown for operation once"));
    let response = agent
        .handle(Request::new(
            "query",
            RequestBody::Query(Query::Task {
                operation_id: "once".into(),
            }),
        ))
        .await;
    assert!(matches!(
        response.result,
        Ok(ResponseBody::Task(Task {
            state: TaskState::OutcomeUnknown,
            ..
        }))
    ));
    // No native actor exists: replaying Shutdown would fail instead of returning the original uncertainty.
    assert!(matches!(
        agent.execute("once".into(), command).await.unwrap(),
        ResponseBody::Task(Task {
            state: TaskState::OutcomeUnknown,
            ..
        })
    ));
}

#[test]
fn corrupt_instances_registry_cannot_be_silently_overwritten() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    std::fs::create_dir(&state).unwrap();
    std::fs::write(state.join("instances.toml"), b"instances = [corrupt").unwrap();
    let result = AgentService::new(ManagerConfig {
        state_dir: state.clone(),
        config_dir: root.path().join("config"),
        ..Default::default()
    });
    assert!(result.is_err());
    assert_eq!(
        std::fs::read(state.join("instances.toml")).unwrap(),
        b"instances = [corrupt"
    );
}

#[tokio::test]
async fn in_process_actor_has_no_legacy_endpoint_and_list_is_readable() {
    let root = tempfile::tempdir().unwrap();
    let config = ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().into(),
        ..Default::default()
    };
    let agent = AgentService::new(config.clone()).unwrap();
    let native = agent.start_native().await.unwrap();
    assert!(!config.state_dir.join("manager.sock").exists());
    let reply = agent
        .handle(Request::new("list", RequestBody::Query(Query::Instances)))
        .await;
    assert!(matches!(reply.result,Ok(ResponseBody::Instances(items))if items.is_empty()));
    let reply = agent
        .handle(Request::new(
            "shutdown",
            RequestBody::Execute {
                operation_id: "stop-once".into(),
                command: Command::Shutdown,
            },
        ))
        .await;
    assert!(reply.result.is_ok());
    tokio::time::timeout(std::time::Duration::from_secs(3), native)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn save_config_routes_core_and_server_with_conflict_and_idempotency() {
    let root = tempfile::tempdir().unwrap();
    let config_dir = root.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let config = ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: config_dir.clone(),
        bin_dir: root.path().join("bin"),
        ..Default::default()
    };
    let agent = AgentService::new(config.clone()).unwrap();
    let server_text = astra_model::config::template(astra_model::CoreKind::Server);
    let server_path = config_dir.join("server.toml");
    std::fs::write(&server_path, &server_text).unwrap();
    agent.registry.add_server("server", &server_path).unwrap();
    let server_id = agent.registry.identity("server").unwrap();

    // Server conflict check must reject stale `original` without modifying disk.
    let conflict = agent
        .handle(Request::new(
            "srv-conflict",
            RequestBody::Execute {
                operation_id: "srv-conflict".into(),
                command: Command::SaveConfig {
                    instance: server_id.clone(),
                    original: "stale".into(),
                    text: format!("# edited\n{server_text}"),
                },
            },
        ))
        .await;
    let err = conflict.result.unwrap_err();
    assert!(matches!(err.code, ErrorCode::Conflict));
    let outcome = err.details.unwrap();
    assert!(matches!(outcome.state, SaveState::Rejected));
    assert_eq!(outcome.operation_id, "srv-conflict");
    assert_eq!(std::fs::read_to_string(&server_path).unwrap(), server_text);

    // Server syntax error is rejected with SaveOutcome details and disk untouched.
    let bad_toml = agent
        .handle(Request::new(
            "srv-bad-toml",
            RequestBody::Execute {
                operation_id: "srv-bad-toml".into(),
                command: Command::SaveConfig {
                    instance: "server".into(),
                    original: server_text.clone(),
                    text: "invalid = [".into(),
                },
            },
        ))
        .await;
    let err = bad_toml.result.unwrap_err();
    assert!(matches!(err.code, ErrorCode::Internal));
    assert_eq!(err.details.unwrap().operation_id, "srv-bad-toml");
    assert_eq!(std::fs::read_to_string(&server_path).unwrap(), server_text);

    // Server identity persists across restart in instances.toml.
    drop(agent);
    let restored = AgentService::new(config).unwrap();
    assert_eq!(restored.registry.identity("server").unwrap(), server_id);
    assert_eq!(restored.registry.resolve(&server_id).unwrap(), "server");

    // Core save routes to SupervisorCommand::Save with operation_id, error mapping, and idempotence.
    let core_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen_calls = core_calls.clone();
    let (client, actor) = crate::manager::InstanceSupervisor::with_test_actor(
        root.path().join("actor"),
        move |command, _| {
            let SupervisorCommand::Save {
                name,
                original,
                text,
            } = command
            else {
                anyhow::bail!("unexpected supervisor command");
            };
            seen_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if original != "orig" {
                return Err(crate::error::message(
                    ErrorCode::Conflict,
                    "Conflict: file changed on disk",
                ));
            }
            assert_eq!(name, "core");
            assert_eq!(text, "new-text");
            Ok(SupervisorResult::Save(crate::save::outcome(
                SaveState::NextStart,
                Some(true),
                Some(false),
                "Core configuration saved",
            )))
        },
    )
    .await
    .unwrap();
    restored
        .registry
        .add_instance(crate::registry::StoredInstance {
            name: "core".into(),
            kind: astra_model::CoreKind::Core,
            config: config_dir.join("core.toml"),
            log_level: Default::default(),
        })
        .unwrap();
    assert!(restored.native.set(client).is_ok());
    let core_id = restored.registry.identity("core").unwrap();

    let save_req = || {
        Request::new(
            "core-save",
            RequestBody::Execute {
                operation_id: "core-save-op".into(),
                command: Command::SaveConfig {
                    instance: core_id.clone(),
                    original: "orig".into(),
                    text: "new-text".into(),
                },
            },
        )
    };
    let ok = restored.handle(save_req()).await;
    let ResponseBody::SaveOutcome(outcome) = ok.result.unwrap() else {
        panic!("expected SaveOutcome");
    };
    assert!(matches!(outcome.state, SaveState::NextStart));
    assert_eq!(outcome.operation_id, "core-save-op");
    assert_eq!(core_calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    // Idempotent retry returns the recorded outcome without calling the actor again.
    let replay = restored.handle(save_req()).await;
    assert!(matches!(replay.result, Ok(ResponseBody::SaveOutcome(_))));
    assert_eq!(core_calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    // Conflict from supervisor is annotated with operation_id and SaveOutcome details.
    let core_conflict = restored
        .handle(Request::new(
            "core-save-conflict",
            RequestBody::Execute {
                operation_id: "core-conflict-op".into(),
                command: Command::SaveConfig {
                    instance: core_id,
                    original: "stale".into(),
                    text: "new-text".into(),
                },
            },
        ))
        .await;
    let err = core_conflict.result.unwrap_err();
    assert!(matches!(err.code, ErrorCode::Conflict));
    assert_eq!(err.details.unwrap().operation_id, "core-conflict-op");
    actor.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn save_config_validates_backs_up_and_writes_server_config_atomically() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let bin_dir = root.path().join("bin");
    let config_dir = root.path().join("config");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    let mock_server = bin_dir.join(astra_platform::platform::executable("astra-server-core"));
    std::fs::write(&mock_server, "#!/bin/sh\ncat >/dev/null\nexit 0\n").unwrap();
    std::fs::set_permissions(&mock_server, std::fs::Permissions::from_mode(0o700)).unwrap();

    let agent = AgentService::new(ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: config_dir.clone(),
        bin_dir,
        ..Default::default()
    })
    .unwrap();
    let original = astra_model::config::template(astra_model::CoreKind::Server);
    let updated = format!("# saved via SaveConfig\n{original}");
    let path = config_dir.join("srv.server.toml");
    std::fs::write(&path, &original).unwrap();
    agent.registry.add_server("srv", &path).unwrap();

    let response = agent
        .handle(Request::new(
            "save-srv",
            RequestBody::Execute {
                operation_id: "save-srv-op".into(),
                command: Command::SaveConfig {
                    instance: "srv".into(),
                    original: original.clone(),
                    text: updated.clone(),
                },
            },
        ))
        .await;
    let ResponseBody::SaveOutcome(outcome) = response.result.unwrap() else {
        panic!("expected SaveOutcome");
    };
    assert!(matches!(outcome.state, SaveState::NextStart));
    assert_eq!(outcome.disk_saved, Some(true));
    assert_eq!(outcome.runtime_applied, Some(false));
    assert_eq!(outcome.operation_id, "save-srv-op");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), updated);
    assert_eq!(
        std::fs::read_to_string(root.path().join("state/backups/srv.server.toml.bak")).unwrap(),
        original
    );
}

#[tokio::test]
async fn server_rejects_log_level_control_as_unsupported() {
    let root = tempfile::tempdir().unwrap();
    let config = ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().into(),
        ..Default::default()
    };
    let agent = AgentService::new(config.clone()).unwrap();
    let native = agent.start_native().await.unwrap();
    let path = config.config_dir.join("server.toml");
    std::fs::write(&path, "# registered server fixture").unwrap();
    agent.registry.add_server("server", &path).unwrap();
    let identity = agent.registry.identity("server").unwrap();
    for body in [
        RequestBody::Query(Query::LogLevel {
            instance: identity.clone(),
        }),
        RequestBody::Execute {
            operation_id: "server-capture-level".into(),
            command: Command::SetLogLevel {
                instance: identity.clone(),
                level: LogLevel::Debug,
            },
        },
    ] {
        let response = agent.handle(Request::new("unsupported-level", body)).await;
        let error = response.result.unwrap_err();
        assert!(matches!(error.code, ErrorCode::Unsupported));
        assert!(error.message.contains("log capture level"));
        assert!(!error.message.contains("Unknown instance"));
    }
    agent.supervisor().unwrap().shutdown().await.unwrap();
    native.await.unwrap().unwrap();
}

#[tokio::test]
#[ignore = "requires freshly built server core binary"]
async fn live_server_start_returns_start_outcome_and_exposes_socket_and_boot_id() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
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
    assert!(binaries
        .join(astra_platform::platform::executable("astra-server-core"))
        .is_file());
    #[cfg(unix)]
    let root = tempfile::Builder::new().prefix("asl-").tempdir_in("/tmp");
    #[cfg(not(unix))]
    let root = tempfile::Builder::new().prefix("asl-").tempdir();
    let root = root.unwrap();
    let config = ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: binaries,
        runtime_dir: Some(root.path().join("runtime")),
        ..Default::default()
    };
    let agent = AgentService::new(config.clone()).unwrap();
    let native = agent.start_native().await.unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let path = config.config_dir.join("server.toml");
    let text = format!("shutdown_timeout_secs=0\n[[listeners]]\ntag='local'\nprotocol='socks5'\nlisten='{address}'\n[[listeners.users]]\nname='test'\npassword='local-test-password'\n");
    std::fs::write(&path, &text).unwrap();
    drop(listener);
    agent.registry.add_server("server", &path).unwrap();
    let instance = agent.registry.identity("server").unwrap();
    let result: Result<()> = async {
        let started = agent
            .execute(
                "start-server".into(),
                Command::Start {
                    instance: instance.clone(),
                },
            )
            .await?;
        anyhow::ensure!(
            matches!(
                started,
                ResponseBody::StartOutcome(StartOutcome::Started { .. })
            ),
            "Server start must return StartOutcome::Started"
        );
        let instances = agent.instances().await?;
        let server_row = instances
            .iter()
            .find(|row| row.id == instance)
            .context("running server missing from instances")?;
        let details = server_row
            .details
            .as_ref()
            .context("running server missing details")?;
        anyhow::ensure!(
            details.control_socket.as_ref()
                == Some(&config.state_dir.join("server-server.sock")),
            "server control_socket missing"
        );
        anyhow::ensure!(
            details
                .boot_id
                .as_deref()
                .is_some_and(|boot| !boot.is_empty()),
            "running server boot_id missing"
        );
        let mut connection = tokio::net::TcpStream::connect(address).await?;
        connection.write_all(&[5, 1, 2]).await?;
        let mut method = [0; 2];
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            connection.read_exact(&mut method),
        )
        .await??;
        anyhow::ensure!(
            method == [5, 2],
            "Server did not negotiate SOCKS authentication"
        );
        drop(connection);
        Ok(())
    }
    .await;
    // Cleanup runs even when an assertion above fails, so a failed live test
    // does not leave an isolated core listening after the test process exits.
    let stop = agent
        .execute("stop-server".into(), Command::Stop { instance })
        .await;
    let shutdown = agent.supervisor().unwrap().shutdown().await;
    native.await.unwrap().unwrap();
    result.unwrap();
    stop.unwrap();
    shutdown.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while agent.server_endpoint("server").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn dispatch_future_does_not_embed_the_command_state_machine() {
    let root = tempfile::tempdir().unwrap();
    let agent = AgentService::new(ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().into(),
        runtime_dir: Some(root.path().join("runtime")),
        ..Default::default()
    })
    .unwrap();
    let request = || Request::new("stack-budget", RequestBody::Query(Query::Hello));
    let dispatch = agent.handle(request());
    let internal = agent.handle_inner(request());
    let service = crate::run_config(agent.config.clone());
    let run = crate::run();
    eprintln!(
        "future bytes: run={} run_config={} handle={} dispatch={}",
        std::mem::size_of_val(&run),
        std::mem::size_of_val(&service),
        std::mem::size_of_val(&dispatch),
        std::mem::size_of_val(&internal)
    );
    assert!(
        std::mem::size_of_val(&dispatch) < 4096,
        "public dispatch must not inline the full command state machine"
    );
    assert!(matches!(dispatch.await.result, Ok(ResponseBody::Hello(_))));
}

#[tokio::test]
async fn shutdown_preserves_uncertainty_from_native_receipt_loss() {
    let root = tempfile::tempdir().unwrap();
    let agent = AgentService::new(ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().join("bin"),
        ..Default::default()
    })
    .unwrap();
    let (client, actor) =
        crate::manager::InstanceSupervisor::with_test_actor(root.path().join("actor"), |_, _| {
            Err(crate::error::message(
                ErrorCode::OutcomeUnknown,
                "关闭确认丢失",
            ))
        })
        .await
        .unwrap();
    assert!(agent.native.set(client).is_ok());
    let response = agent
        .handle(Request::new(
            "shutdown",
            RequestBody::Execute {
                operation_id: "shutdown-once".into(),
                command: Command::Shutdown,
            },
        ))
        .await;
    assert!(matches!(
        response.result,
        Err(ApiError {
            code: ErrorCode::OutcomeUnknown,
            ..
        })
    ));
    assert!(matches!(
        agent.registry.task("shutdown-once").unwrap().state,
        TaskState::OutcomeUnknown
    ));
    actor.abort();
}

#[tokio::test]
async fn routing_document_and_save_routing_enforce_scope_conflict_and_validation() {
    let root = tempfile::tempdir().unwrap();
    let config_dir = root.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let agent = AgentService::new(ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: config_dir.clone(),
        bin_dir: root.path().join("bin"),
        ..Default::default()
    })
    .unwrap();
    let server_path = config_dir.join("edge.server.toml");
    std::fs::write(
        &server_path,
        astra_model::config::template(astra_model::CoreKind::Server),
    )
    .unwrap();
    agent.registry.add_server("srv", &server_path).unwrap();

    let core_config = config_dir.join("core.toml");
    std::fs::write(
        &core_config,
        astra_model::config::template(astra_model::CoreKind::Core),
    )
    .unwrap();
    agent
        .registry
        .add_instance(crate::registry::StoredInstance {
            name: "core".into(),
            kind: astra_model::CoreKind::Core,
            config: core_config.clone(),
            log_level: Default::default(),
        })
        .unwrap();

    let task = agent.start_native().await.unwrap();
    let supervisor = agent.supervisor().unwrap().clone();

    let server_query = agent
        .handle(Request::new(
            "srv-routing",
            RequestBody::Query(Query::RoutingDocument {
                instance: "srv".into(),
            }),
        ))
        .await;
    assert!(matches!(
        server_query.result,
        Err(ApiError {
            code: ErrorCode::Unsupported,
            ..
        })
    ));

    let server_save = agent
        .handle(Request::new(
            "srv-save-routing",
            RequestBody::Execute {
                operation_id: "srv-save-routing".into(),
                command: Command::SaveRouting {
                    instance: "srv".into(),
                    original: String::new(),
                    text: "default_action = 'direct'\n".into(),
                },
            },
        ))
        .await;
    assert!(matches!(
        server_save.result,
        Err(ApiError {
            code: ErrorCode::Unsupported,
            ..
        })
    ));

    let routing_path = astra_model::config::routing::routing_path_for(&core_config);
    assert!(!routing_path.exists());

    let doc_reply = agent
        .handle(Request::new(
            "core-routing",
            RequestBody::Query(Query::RoutingDocument {
                instance: "core".into(),
            }),
        ))
        .await;
    let Ok(ResponseBody::Document(doc)) = doc_reply.result else {
        panic!("expected routing Document, got {:?}", doc_reply.result);
    };
    assert_eq!(doc.path, std::fs::canonicalize(&routing_path).unwrap());
    assert!(doc.text.contains("default_action"));

    let conflict_save = agent
        .handle(Request::new(
            "core-save-conflict",
            RequestBody::Execute {
                operation_id: "core-save-conflict".into(),
                command: Command::SaveRouting {
                    instance: "core".into(),
                    original: "stale".into(),
                    text: "default_action = 'direct'\n".into(),
                },
            },
        ))
        .await;
    assert!(matches!(
        conflict_save.result,
        Err(ApiError {
            code: ErrorCode::Conflict,
            ..
        })
    ));

    let invalid_save = agent
        .handle(Request::new(
            "core-save-invalid",
            RequestBody::Execute {
                operation_id: "core-save-invalid".into(),
                command: Command::SaveRouting {
                    instance: "core".into(),
                    original: doc.text.clone(),
                    text: "[routing]\ndefault_action = 'direct'\n".into(),
                },
            },
        ))
        .await;
    assert!(invalid_save.result.is_err());

    let task_record = agent.registry.task("core-save-invalid").unwrap();
    assert!(matches!(task_record.state, TaskState::Failed));

    supervisor.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn node_sources_and_nodes_document_enforce_scope_writability_and_path_confinement() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let config_dir = std::fs::canonicalize(root.path()).unwrap().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let agent = AgentService::new(ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: config_dir.clone(),
        bin_dir: root.path().join("bin"),
        ..Default::default()
    })
    .unwrap();
    let server_path = config_dir.join("srv.server.toml");
    std::fs::write(
        &server_path,
        astra_model::config::template(astra_model::CoreKind::Server),
    )
    .unwrap();
    agent.registry.add_server("srv", &server_path).unwrap();

    let shared_path = config_dir.join("nodes/shared.toml");
    std::fs::create_dir_all(shared_path.parent().unwrap()).unwrap();
    std::fs::write(
        &shared_path,
        "[[outbounds]]\ntag = 's1'\nkind = 'socks5'\nserver = '127.0.0.1:1081'\n\
         [[outbounds]]\ntag = 's2'\nkind = 'http'\nserver = '127.0.0.1:1082'\n",
    )
    .unwrap();
    let readonly_path = config_dir.join("nodes/ro.toml");
    std::fs::write(
        &readonly_path,
        "[[outbounds]]\ntag = 'ro1'\nkind = 'socks5'\nserver = '127.0.0.1:1083'\n",
    )
    .unwrap();
    std::fs::set_permissions(&readonly_path, std::fs::Permissions::from_mode(0o444)).unwrap();

    let core_config = config_dir.join("core.toml");
    std::fs::write(
        &core_config,
        "socks5_listen = '127.0.0.1:1080'\nnode_files = ['nodes/shared.toml', 'nodes/ro.toml']\n",
    )
    .unwrap();
    agent
        .registry
        .add_instance(crate::registry::StoredInstance {
            name: "core".into(),
            kind: astra_model::CoreKind::Core,
            config: core_config.clone(),
            log_level: Default::default(),
        })
        .unwrap();
    let task = agent.start_native().await.unwrap();
    let supervisor = agent.supervisor().unwrap().clone();

    let srv_sources = agent
        .handle(Request::new(
            "srv-sources",
            RequestBody::Query(Query::NodeSources {
                instance: "srv".into(),
            }),
        ))
        .await;
    assert!(matches!(
        srv_sources.result,
        Err(ApiError {
            code: ErrorCode::Unsupported,
            ..
        })
    ));

    let sources_reply = agent
        .handle(Request::new(
            "core-sources",
            RequestBody::Query(Query::NodeSources {
                instance: "core".into(),
            }),
        ))
        .await;
    let ResponseBody::NodeSources(sources) = sources_reply.result.unwrap() else {
        panic!("expected NodeSources");
    };
    assert_eq!(sources.len(), 3);
    assert_eq!(sources[0].kind, NodeSourceKind::Companion);
    assert_eq!(sources[0].relative_or_name, "core.nodes.toml");
    assert!(!sources[0].exists);
    assert!(sources[0].writable);
    assert_eq!(sources[0].outbound_count, 0);
    assert_eq!(sources[0].subscription_url, None);

    assert_eq!(sources[1].kind, NodeSourceKind::External);
    assert_eq!(sources[1].relative_or_name, "nodes/shared.toml");
    assert!(sources[1].exists);
    assert!(sources[1].writable);
    assert_eq!(sources[1].outbound_count, 2);
    assert_eq!(sources[1].subscription_url, None);

    assert_eq!(sources[2].kind, NodeSourceKind::External);
    assert_eq!(sources[2].relative_or_name, "nodes/ro.toml");
    assert!(sources[2].exists);
    assert!(!sources[2].writable);
    assert_eq!(sources[2].outbound_count, 1);
    assert_eq!(sources[2].subscription_url, None);

    let companion_path = astra_model::config::nodes::nodes_path_for(&core_config);
    let doc_reply = agent
        .handle(Request::new(
            "core-nodes-doc",
            RequestBody::Query(Query::NodesDocument {
                instance: "core".into(),
                path: None,
            }),
        ))
        .await;
    let ResponseBody::NodesDocument(doc) = doc_reply.result.unwrap() else {
        panic!("expected NodesDocument");
    };
    assert!(!doc.exists);
    assert!(doc.writable);
    assert!(doc.text.is_empty());
    assert_eq!(doc.path, companion_path);
    assert!(!companion_path.exists(), "must not auto-create companion");

    let shared_doc = agent
        .handle(Request::new(
            "shared-doc",
            RequestBody::Query(Query::NodesDocument {
                instance: "core".into(),
                path: Some(shared_path.clone()),
            }),
        ))
        .await;
    let ResponseBody::NodesDocument(shared_doc) = shared_doc.result.unwrap() else {
        panic!("expected shared NodesDocument");
    };
    assert!(shared_doc.exists);
    assert!(shared_doc.writable);
    assert!(shared_doc.text.contains("s1"));

    let outside = config_dir.join("outside.toml");
    std::fs::write(&outside, "").unwrap();
    let rejected = agent
        .handle(Request::new(
            "outside-doc",
            RequestBody::Query(Query::NodesDocument {
                instance: "core".into(),
                path: Some(outside),
            }),
        ))
        .await;
    assert!(matches!(
        rejected.result,
        Err(ApiError {
            code: ErrorCode::InvalidRequest,
            ..
        })
    ));

    let _ = std::fs::set_permissions(&readonly_path, std::fs::Permissions::from_mode(0o600));
    supervisor.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn save_nodes_and_save_bundle_validate_backup_and_roll_back() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(root.path()).unwrap();
    let bin_dir = base.join("bin");
    let config_dir = base.join("config");
    let state_dir = base.join("state");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();

    let log_file = base.join("core-cli.log");
    let mock_core = bin_dir.join(astra_platform::platform::executable("astra-core"));
    std::fs::write(
        &mock_core,
        format!(
            "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$*\" >> '{}'\ncat > '{}.stdin'\nexit 0\n",
            log_file.display(),
            log_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&mock_core, std::fs::Permissions::from_mode(0o700)).unwrap();

    let agent = AgentService::new(ManagerConfig {
        state_dir: state_dir.clone(),
        config_dir: config_dir.clone(),
        bin_dir,
        ..Default::default()
    })
    .unwrap();

    let core_path = config_dir.join("core.toml");
    let initial_core = "socks5_listen = '127.0.0.1:1080'\n";
    let routing_path = astra_model::config::routing::routing_path_for(&core_path);
    let initial_routing = "default_action = 'direct'\n";
    std::fs::write(&core_path, initial_core).unwrap();
    std::fs::write(&routing_path, initial_routing).unwrap();
    agent
        .registry
        .add_instance(crate::registry::StoredInstance {
            name: "core".into(),
            kind: astra_model::CoreKind::Core,
            config: core_path.clone(),
            log_level: Default::default(),
        })
        .unwrap();
    let task = agent.start_native().await.unwrap();
    let supervisor = agent.supervisor().unwrap().clone();

    // 1. SaveNodes creates companion file when original is None.
    let node_v1 = "[[outbounds]]\ntag = 'n1'\nkind = 'socks5'\nserver = '127.0.0.1:1081'\n";
    let save_new = agent
        .handle(Request::new(
            "save-nodes-new",
            RequestBody::Execute {
                operation_id: "save-nodes-new".into(),
                command: Command::SaveNodes {
                    instance: "core".into(),
                    path: None,
                    original: None,
                    text: node_v1.into(),
                },
            },
        ))
        .await;
    let ResponseBody::SaveOutcome(outcome) = save_new.result.unwrap() else {
        panic!("expected SaveOutcome");
    };
    assert!(matches!(outcome.state, SaveState::NextStart));
    let companion_path = astra_model::config::nodes::nodes_path_for(&core_path);
    assert_eq!(std::fs::read_to_string(&companion_path).unwrap(), node_v1);
    let cli_log = std::fs::read_to_string(&log_file).unwrap();
    assert!(cli_log.contains("--check-nodes-stdin"));
    assert!(!cli_log.contains("--node-file"));

    // 2. SaveNodes with original: None conflicts now that companion exists.
    let conflict = agent
        .handle(Request::new(
            "save-nodes-conflict",
            RequestBody::Execute {
                operation_id: "save-nodes-conflict".into(),
                command: Command::SaveNodes {
                    instance: "core".into(),
                    path: None,
                    original: None,
                    text: node_v1.into(),
                },
            },
        ))
        .await;
    assert!(matches!(
        conflict.result.unwrap_err().code,
        ErrorCode::Conflict
    ));

    // 3. SaveBundle updates core.toml + routing.toml + creates new external node_files entry atomically.
    let ext_path = config_dir.join("nodes/ext.toml");
    let updated_core = "socks5_listen = '127.0.0.1:1080'\nnode_files = ['nodes/ext.toml']\n";
    let updated_routing = "default_action = 'proxy:PROXY'\n";
    let ext_nodes = "[[outbounds]]\ntag = 'e1'\nkind = 'http'\nserver = '127.0.0.1:1082'\n";
    let bundle_res = agent
        .handle(Request::new(
            "save-bundle-1",
            RequestBody::Execute {
                operation_id: "save-bundle-1".into(),
                command: Command::SaveBundle {
                    instance: "core".into(),
                    files: vec![
                        BundleFileWrite {
                            scope: FileScope::Config,
                            path: None,
                            original: Some(initial_core.into()),
                            text: updated_core.into(),
                        },
                        BundleFileWrite {
                            scope: FileScope::Routing,
                            path: None,
                            original: Some(initial_routing.into()),
                            text: updated_routing.into(),
                        },
                        BundleFileWrite {
                            scope: FileScope::Nodes,
                            path: Some(ext_path.clone()),
                            original: None,
                            text: ext_nodes.into(),
                        },
                    ],
                },
            },
        ))
        .await;
    let ResponseBody::SaveOutcome(bundle_out) = bundle_res.result.unwrap() else {
        panic!("expected bundle SaveOutcome");
    };
    assert!(matches!(bundle_out.state, SaveState::NextStart));
    assert_eq!(std::fs::read_to_string(&core_path).unwrap(), updated_core);
    assert_eq!(std::fs::read_to_string(&routing_path).unwrap(), updated_routing);
    assert_eq!(std::fs::read_to_string(&ext_path).unwrap(), ext_nodes);
    assert_eq!(
        std::fs::read_to_string(state_dir.join("backups/core.toml.bak")).unwrap(),
        initial_core
    );
    assert_eq!(
        std::fs::read_to_string(state_dir.join("backups/core.routing.toml.bak")).unwrap(),
        initial_routing
    );
    let cli_log = std::fs::read_to_string(&log_file).unwrap();
    assert!(cli_log.contains("--check-bundle-stdin"));

    // 4. SaveNodes on external node file passes --node-file and creates hashed .bak backup.
    let ext_nodes_v2 = "[[outbounds]]\ntag = 'e2'\nkind = 'http'\nserver = '127.0.0.1:1083'\n";
    agent
        .handle(Request::new(
            "save-nodes-ext",
            RequestBody::Execute {
                operation_id: "save-nodes-ext".into(),
                command: Command::SaveNodes {
                    instance: "core".into(),
                    path: Some(ext_path.clone()),
                    original: Some(ext_nodes.into()),
                    text: ext_nodes_v2.into(),
                },
            },
        ))
        .await
        .result
        .unwrap();
    let cli_log = std::fs::read_to_string(&log_file).unwrap();
    assert!(cli_log.contains("--node-file"));
    let has_hashed_bak = std::fs::read_dir(state_dir.join("backups"))
        .unwrap()
        .filter_map(|e| e.ok())
        .any(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("core.node.") && name.ends_with(".toml.bak")
        });
    assert!(has_hashed_bak);

    supervisor.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
}
