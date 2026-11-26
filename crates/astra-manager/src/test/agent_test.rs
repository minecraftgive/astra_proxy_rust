use super::*;

#[tokio::test]
async fn remote_process_picker_reads_target_agent_and_filters_before_limiting() {
    let root = tempfile::tempdir().unwrap();
    let agent = AgentService::new(ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        ..Default::default()
    })
    .unwrap();
    let exe = std::env::current_exe().unwrap();
    let request = Request::new(
        "picker",
        RequestBody::Query(Query::RunningProcesses {
            filter: exe.file_name().unwrap().to_string_lossy().into_owned(),
        }),
    );
    let Ok(ResponseBody::RunningProcesses { programs, .. }) =
        agent.handle_remote(request).await.result
    else {
        panic!("expected executable identities from the selected Agent");
    };
    assert!(programs.len() <= 128);
    let own = programs
        .iter()
        .find(|p| p.pid == std::process::id())
        .unwrap();
    assert_eq!(
        Path::new(&own.path).canonicalize().unwrap(),
        exe.canonicalize().unwrap()
    );
}

#[tokio::test]
async fn installation_capability_is_read_only_and_remote_helpers_are_rejected() {
    let root = tempfile::tempdir().unwrap();
    let agent = AgentService::new(ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().join("absent-package"),
        ..Default::default()
    })
    .unwrap();
    let hello = agent
        .handle(Request::new("hello", RequestBody::Query(Query::Hello)))
        .await;
    assert!(
        matches!(hello.result, Ok(ResponseBody::Hello(Hello { version, role, build_id, .. })) if version == astra_ipc::management::v2::VERSION && role == "agent" && build_id == env!("CARGO_PKG_VERSION"))
    );
    let status = agent
        .handle_remote(Request::new(
            "status",
            RequestBody::Query(Query::InstallationStatus),
        ))
        .await;
    assert!(
        matches!(status.result, Ok(ResponseBody::InstallationStatus(InstallationStatus { packages, .. })) if packages.is_empty())
    );
    let launch = agent
        .handle_remote(Request::new(
            "remote-helper",
            RequestBody::Local(LocalCommand::PrepareInstallation {
                package_id: "untrusted".into(),
                expected_release_id: "version".into(),
                scope: InstallationScope::System,
            }),
        ))
        .await;
    assert!(matches!(
        launch.result,
        Err(ApiError {
            code: ErrorCode::RequiresLocalAction,
            ..
        })
    ));
    assert!(!agent.config.bin_dir.exists());
}

#[tokio::test]
async fn stale_installation_selection_has_a_durable_failed_task_and_is_not_replayed() {
    let root = tempfile::tempdir().unwrap();
    let agent = AgentService::new(ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().join("absent-package"),
        ..Default::default()
    })
    .unwrap();
    let command = Command::InstallCurrentPackage {
        package_id: "stale".into(),
        expected_release_id: "version".into(),
        scope: InstallationScope::User,
    };
    let response = agent
        .handle(Request::new(
            "install",
            RequestBody::Execute {
                operation_id: "installation-once".into(),
                command: command.clone(),
            },
        ))
        .await;
    assert!(matches!(
        response.result,
        Err(ApiError {
            code: ErrorCode::Conflict,
            ..
        })
    ));
    let replay = agent
        .execute("installation-once".into(), command)
        .await
        .unwrap();
    assert!(matches!(
        replay,
        ResponseBody::Task(Task {
            state: TaskState::Failed,
            ..
        })
    ));
    assert!(!agent.config.bin_dir.exists());
}

#[cfg(windows)]
#[tokio::test]
async fn execute_tun_carries_no_uac_policy_and_accepts_the_service_replacement_pid() {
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

    for (id, instance) in [("enabled", "proxy"), ("missing", "missing-service")] {
        let response = agent
            .handle_remote(Request::new(
                id,
                RequestBody::Execute {
                    operation_id: format!("tun-{id}"),
                    command: Command::Runtime {
                        instance: instance.into(),
                        command: RuntimeCommand::Tun(true),
                        expected_pid: Some(123),
                    },
                },
            ))
            .await;
        if instance == "proxy" {
            let ResponseBody::Runtime(RuntimeSnapshot::Client(snapshot)) = response.result.unwrap()
            else {
                panic!("expected runtime snapshot");
            };
            assert_eq!(snapshot["pid"], 456);
            assert_eq!(snapshot["tun"], true);
        } else {
            assert!(matches!(
                response.result,
                Err(ApiError {
                    code: ErrorCode::RequiresLocalAction,
                    ..
                })
            ));
        }
    }

    let local = || {
        Request::new(
            "local-tun",
            RequestBody::Local(LocalCommand::EnableTun {
                instance: "proxy".into(),
                expected_pid: Some(123),
            }),
        )
    };
    assert!(agent.handle(local()).await.result.is_ok());
    assert!(matches!(
        agent.handle_remote(local()).await.result,
        Err(ApiError {
            code: ErrorCode::RequiresLocalAction,
            ..
        })
    ));
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            ("proxy".into(), Some(123), false),
            ("missing-service".into(), Some(123), false),
            ("proxy".into(), Some(123), true),
        ]
    );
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
        .store
        .add_instance(crate::store::StoredInstance {
            name: "core".into(),
            kind: astra_model::CoreKind::Core,
            config: core_path.clone(),
            log_level: Default::default(),
        })
        .await
        .unwrap();
    let native = agent.start_native().await.unwrap();
    let server_path = config.config_dir.join("server.toml");
    std::fs::write(&server_path, "auto_start = true\n").unwrap();
    agent
        .store
        .add_server("server", &server_path)
        .await
        .unwrap();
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
            .handle_remote(Request::new(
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
async fn monitor_queries_resolve_instance_ids_and_are_readonly_for_core_and_server() {
    let root = tempfile::tempdir().unwrap();
    let config = ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().into(),
        runtime_dir: Some(root.path().join("runtime")),
        ..Default::default()
    };
    let agent = AgentService::new(config.clone()).unwrap();
    let core_path = config.config_dir.join("core-monitor.toml");
    std::fs::create_dir_all(&config.config_dir).unwrap();
    std::fs::write(
        &core_path,
        astra_app::Document::template(astra_model::CoreKind::Core),
    )
    .unwrap();
    agent
        .store
        .add_instance(crate::store::StoredInstance {
            name: "core-monitor".into(),
            kind: astra_model::CoreKind::Core,
            config: core_path,
            log_level: Default::default(),
        })
        .await
        .unwrap();
    let native = agent.start_native().await.unwrap();
    let server_path = config.config_dir.join("server-monitor.toml");
    std::fs::write(&server_path, "# monitor fixture").unwrap();
    agent
        .store
        .add_server("server-monitor", &server_path)
        .await
        .unwrap();
    let instances = agent.instances().await.unwrap();
    assert_eq!(instances.len(), 2);
    for instance in instances {
        assert_ne!(
            instance.id, instance.name,
            "Fixture must exercise durable UUID addressing"
        );
        assert!(instance.capabilities.iter().any(|c| c == "monitor"));
        if instance.kind == InstanceKind::Core {
            assert!(instance.capabilities.iter().any(|c| c == "explain_route"));
            assert!(!instance.capabilities.iter().any(|c| c == "bind_start"));
        }
        let response = agent
            .handle_remote(Request::new(
                "monitor",
                RequestBody::Query(Query::Monitor {
                    instance: instance.id.clone(),
                }),
            ))
            .await;
        let ResponseBody::Monitor(sample) = response.result.unwrap() else {
            panic!("Expected monitor response");
        };
        assert_eq!(sample.instance, instance.id);
        assert_eq!(sample.pid, None);
        assert_eq!(sample.cpu_percent, None);
        assert_eq!(sample.upload_bytes, None);
        assert_eq!(sample.error, None);
    }
    assert!(
        matches!(agent.query(Query::Tasks { limit: None }).await.unwrap(), ResponseBody::Tasks(tasks) if tasks.is_empty())
    );
    assert!(agent
        .query(Query::Monitor {
            instance: "unknown-monitor".into()
        })
        .await
        .is_err());
    let core_id = agent
        .instances()
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.kind == InstanceKind::Core)
        .unwrap()
        .id;
    let stopped_explain = agent
        .handle(Request::new(
            "explain-stopped",
            RequestBody::Execute {
                operation_id: "explain-stopped".into(),
                command: Command::ExplainRoute {
                    instance: core_id,
                    request: astra_ipc::management::v2::RouteQuery {
                        host: "example.com".into(),
                        port: 443,
                        network: astra_model::Network::Tcp,
                        inbound: astra_model::Inbound::Socks5,
                        destination_ip: None,
                        process: None,
                    },
                },
            },
        ))
        .await;
    assert!(
        stopped_explain.result.as_ref().is_err_and(|e| e
            .message
            .contains("Start the core instance before querying a route")),
        "unexpected explain_route response for stopped core: {stopped_explain:?}"
    );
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
    let fingerprint = store::revision(&serde_json::to_string(&command).unwrap());
    agent.store.begin("once", &fingerprint).await.unwrap();
    let connection =
        rusqlite::Connection::open(config.state_dir.join("management.sqlite")).unwrap();
    connection.execute_batch("CREATE TRIGGER fail_finish BEFORE UPDATE ON operations BEGIN SELECT RAISE(FAIL, 'injected disk failure'); END;").unwrap();
    let result = Ok(ResponseBody::Done {
        message: "side effect completed".into(),
    });
    assert!(agent
        .finish_operation("once", &result)
        .await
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
    connection
        .execute_batch("DROP TRIGGER fail_finish;")
        .unwrap();
}
#[test]
fn established_identity_database_cannot_be_silently_recreated() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    std::fs::create_dir(&state).unwrap();
    std::fs::write(state.join("management-state-v2"), b"2\n").unwrap();
    let result = AgentService::new(ManagerConfig {
        state_dir: state.clone(),
        config_dir: root.path().join("config"),
        ..Default::default()
    });
    assert!(result.is_err());
    assert!(!state.join("management.sqlite").exists());
}
#[tokio::test]
async fn in_process_actor_has_no_legacy_endpoint_and_remote_elevation_is_refused() {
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
        .handle_remote(Request::new(
            "local",
            RequestBody::Local(LocalCommand::EnableTun {
                instance: "untrusted".into(),
                expected_pid: None,
            }),
        ))
        .await;
    assert!(matches!(
        reply.result,
        Err(ApiError {
            code: ErrorCode::RequiresLocalAction,
            ..
        })
    ));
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
async fn draft_schema_uses_current_document_and_stale_apply_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let config = ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().into(),
        ..Default::default()
    };
    let agent = AgentService::new(config.clone()).unwrap();
    let text = astra_app::Document::template(astra_model::CoreKind::Server);
    let path = config.config_dir.join("source.toml");
    std::fs::write(&path, &text).unwrap();
    agent.store.add_server("server", &path).await.unwrap();
    let opened = agent
        .draft(DraftCommand::Open {
            instance: "server".into(),
            draft_id: "shared".into(),
        })
        .await
        .unwrap();
    let ResponseBody::Draft(draft) = opened else {
        panic!()
    };
    let updated = agent
        .draft(DraftCommand::Edit {
            draft_id: draft.id.clone(),
            expected_revision: draft.revision.clone(),
            text: format!("# retained comment\n{text}"),
        })
        .await
        .unwrap();
    assert!(matches!(updated, ResponseBody::Draft(_)));
    let error = agent
        .draft(DraftCommand::Edit {
            draft_id: draft.id.clone(),
            expected_revision: draft.revision,
            text: "bad".into(),
        })
        .await
        .unwrap_err();
    assert!(matches!(crate::error::code(&error), ErrorCode::Conflict));
    assert!(matches!(
        agent
            .draft(DraftCommand::Schema {
                draft_id: draft.id.clone(),
                path: vec![]
            })
            .await
            .unwrap(),
        ResponseBody::Schema(_)
    ));
    assert_eq!(std::fs::read_to_string(path).unwrap(), text);
    let identity = draft.instance;
    drop(agent);
    let restored = AgentService::new(config).unwrap();
    assert_eq!(restored.store.identity("server").await.unwrap(), identity);
    assert!(restored
        .store
        .draft("shared")
        .await
        .unwrap()
        .text
        .starts_with("# retained comment"));
}

#[tokio::test]
async fn server_logs_remain_readable_without_log_level_control() {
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
    agent.store.add_server("server", &path).await.unwrap();
    let identity = agent.store.identity("server").await.unwrap();
    let ResponseBody::Capabilities(capabilities) = agent
        .query(Query::Capabilities {
            instance: identity.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("Expected server capabilities");
    };
    assert!(capabilities.iter().any(|c| c == "logs"));
    assert!(!capabilities.iter().any(|c| c == "log_level"));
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
    let text = b"Server ready: saved log remains available\n";
    let older =
        astra_platform::log_sessions::new_session(&config.state_dir, "server-server").unwrap();
    std::fs::write(&older, text).unwrap();
    let ResponseBody::LogChunk(LogChunk::Data { bytes, .. }) = agent
        .query(Query::LogChunk {
            instance: identity.clone(),
            cursor: None,
            session: None,
        })
        .await
        .unwrap()
    else {
        panic!("Stopped servers must retain access to their log file");
    };
    assert_eq!(bytes.as_slice(), text);
    // A later session becomes current; the earlier one stays selectable.
    let newer =
        astra_platform::log_sessions::new_session(&config.state_dir, "server-server").unwrap();
    std::fs::write(&newer, b"second session\n").unwrap();
    let ResponseBody::LogSessions(sessions) = agent
        .query(Query::LogSessions {
            instance: identity.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("Log sessions must be listed");
    };
    assert_eq!(sessions.len(), 2);
    assert!(sessions[0].current && !sessions[1].current);
    for (session, expected) in [
        (None, b"second session\n".as_slice()),
        (Some(sessions[1].id.clone()), text.as_slice()),
    ] {
        let ResponseBody::LogChunk(LogChunk::Data { bytes, more, .. }) = agent
            .query(Query::LogChunk {
                instance: identity.clone(),
                cursor: None,
                session,
            })
            .await
            .unwrap()
        else {
            panic!("Selected sessions must be readable");
        };
        assert_eq!(bytes.as_slice(), expected);
        assert!(!more);
    }
    let error = agent
        .query(Query::LogChunk {
            instance: identity,
            cursor: None,
            session: Some("../manager".into()),
        })
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("log session not found"));
    agent.supervisor().unwrap().shutdown().await.unwrap();
    native.await.unwrap().unwrap();
}

#[tokio::test]
#[ignore = "requires freshly built server core binary"]
async fn live_server_prepare_starts_existing_profile_and_streams_logs() {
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
    agent.store.add_server("server", &path).await.unwrap();
    let instance = agent.store.identity("server").await.unwrap();
    let result: Result<()> = async {
        let prepared = agent
            .execute(
                "prepare-server".into(),
                Command::PrepareConfig {
                    instance: instance.clone(),
                },
            )
            .await?;
        anyhow::ensure!(
            matches!(prepared, ResponseBody::Done { message } if message.is_empty()),
            "A valid existing server profile must not be returned as a new document"
        );
        anyhow::ensure!(
            std::fs::read_to_string(&path)? == text,
            "Preparation changed the profile"
        );
        agent
            .execute(
                "start-server".into(),
                Command::Start {
                    instance: instance.clone(),
                },
            )
            .await?;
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
        let logs = agent
            .query(Query::LogChunk {
                instance: instance.clone(),
                cursor: None,
                session: None,
            })
            .await?;
        anyhow::ensure!(
            matches!(logs, ResponseBody::LogChunk(LogChunk::Data { bytes, .. })
            if String::from_utf8_lossy(&bytes).contains("Server ready: 1 listeners")),
            "Server startup log was not streamed"
        );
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
        agent.store.task("shutdown-once").await.unwrap().state,
        TaskState::OutcomeUnknown
    ));
    actor.abort();
}

#[test]
fn maintenance_selected_overrides_keeps_only_select_groups() {
    use astra_model::runtime::Group;
    let groups = vec![
        Group {
            name: "PROXY".into(),
            mode: "select".into(),
            selected: Some("Auto".into()),
            testing: false,
            members: vec![],
        },
        Group {
            name: "Auto".into(),
            mode: "url-test".into(),
            selected: Some("node-a".into()),
            testing: false,
            members: vec![],
        },
        Group {
            name: "Fallback".into(),
            mode: "fallback".into(),
            selected: Some("node-b".into()),
            testing: false,
            members: vec![],
        },
        Group {
            name: "LB".into(),
            mode: "load-balance".into(),
            selected: Some("node-c".into()),
            testing: false,
            members: vec![],
        },
    ];
    let selected = maintenance::selected_overrides(groups);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected.get("PROXY").map(String::as_str), Some("Auto"));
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
        astra_app::Document::template(astra_model::CoreKind::Server),
    )
    .unwrap();
    agent.store.add_server("srv", &server_path).await.unwrap();

    let core_config = config_dir.join("core.toml");
    std::fs::write(
        &core_config,
        astra_app::Document::template(astra_model::CoreKind::Core),
    )
    .unwrap();
    agent
        .store
        .add_instance(crate::store::StoredInstance {
            name: "core".into(),
            kind: astra_model::CoreKind::Core,
            config: core_config.clone(),
            log_level: Default::default(),
        })
        .await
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

    let task_record = agent.store.task("core-save-invalid").await.unwrap();
    assert!(matches!(task_record.state, TaskState::Failed));

    supervisor.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
}
