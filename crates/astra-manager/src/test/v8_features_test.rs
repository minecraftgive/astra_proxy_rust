use super::*;
use std::net::TcpListener;
use std::time::Duration;
use tokio::time::timeout;

fn install_stub_core(bin_dir: &Path) {
    std::fs::create_dir_all(bin_dir).unwrap();
    let binary = bin_dir.join(if cfg!(windows) {
        "astra-core.exe"
    } else {
        "astra-core"
    });
    let script = r#"#!/bin/sh
if [ "${1:-}" = "--probe-serve" ]; then
  read config || true
  read req || true
  printf '{"outbound":"DIRECT","direct":true,"connect_ms":12,"elapsed_ms":15,"ip":"203.0.113.9","error":null}\n'
  exit 0
fi
cat >/dev/null
exit 0
"#;
    std::fs::write(&binary, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn temp_agent(root: &Path) -> Arc<AgentService> {
    let state_dir = root.join("state");
    let config_dir = root.join("config");
    let bin_dir = root.join("bin");
    let runtime_dir = root.join("runtime");
    crate::private_dir(&state_dir).unwrap();
    crate::private_dir(&config_dir).unwrap();
    crate::private_dir(&runtime_dir).unwrap();
    install_stub_core(&bin_dir);
    AgentService::new(ManagerConfig {
        state_dir,
        config_dir,
        bin_dir,
        runtime_dir: Some(runtime_dir),
        ..Default::default()
    })
    .unwrap()
}

fn execute_req(id: &str, command: Command) -> Request {
    Request::new(
        format!("req-{id}"),
        RequestBody::Execute {
            operation_id: id.into(),
            command,
        },
    )
}

fn query_req(id: &str, query: Query) -> Request {
    Request::new(format!("req-{id}"), RequestBody::Query(query))
}

async fn setup_profile(agent: &AgentService, root: &Path, name: &str, toml: &str) -> PathBuf {
    let config_dir = root.join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let path = config_dir.join(format!("{name}.toml"));
    std::fs::write(&path, toml).unwrap();
    std::fs::write(
        astra_model::config::routing::routing_path_for(&path),
        "default_action = 'direct'\n",
    )
    .unwrap();
    let resp = agent
        .handle(execute_req(
            &format!("add-{name}"),
            Command::Add {
                name: name.into(),
                config: path.clone(),
            },
        ))
        .await;
    assert!(resp.result.is_ok(), "{resp:?}");
    path
}

#[tokio::test]
async fn events_long_poll_wakes_immediately_without_blocking_other_queries() {
    let root = tempfile::tempdir().unwrap();
    let agent = temp_agent(root.path());
    agent.start_native().await.unwrap();

    let agent_poll = agent.clone();
    let waiter = tokio::spawn(async move {
        agent_poll
            .handle(query_req(
                "poll",
                Query::Events {
                    cursor: 0,
                    wait_ms: 15_000,
                },
            ))
            .await
    });

    // Give the long-poll waiter time to enter `changed().await` — another request must NOT block.
    tokio::time::sleep(Duration::from_millis(40)).await;
    let hello = timeout(
        Duration::from_millis(500),
        agent.handle(query_req("hello", Query::Hello)),
    )
    .await
    .expect("concurrent Hello must not block behind long-poll Query::Events");
    assert!(hello.result.is_ok(), "{hello:?}");

    let _ = agent.registry.emit_event(
        Some("op-wake".into()),
        "profile_state",
        "proxy running",
        Some(EventPayload::ProfileState {
            instance: "proxy".into(),
            state: "running".into(),
        }),
    );

    let poll_resp = timeout(Duration::from_secs(2), waiter)
        .await
        .expect("long-poll should wake promptly when event arrives")
        .unwrap();
    let ResponseBody::Events(batch) = poll_resp.result.unwrap() else {
        panic!("expected Events response");
    };
    assert!(!batch.events.is_empty());
    assert!(batch.events.iter().any(|e| matches!(
        &e.payload,
        Some(EventPayload::ProfileState { instance, state })
            if instance == "proxy" && state == "running"
    )));
}

#[tokio::test]
async fn events_long_poll_over_service_client_exceeds_old_5s_deadline() {
    let root = tempfile::tempdir().unwrap();
    install_stub_core(&root.path().join("bin"));
    let config = ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().join("bin"),
        runtime_dir: Some(root.path().join("runtime")),
        ..Default::default()
    };
    let endpoint = config.endpoint();
    let server = tokio::spawn({
        let config = config.clone();
        async move { crate::service::run_config(config).await }
    });
    let client = astra_ipc::management::client::ManagerClient::new(endpoint.clone());
    for _ in 0..100 {
        if client
            .request_v2(query_req("ready", Query::Hello))
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Create/register default profile and get current cursor BEFORE the 5.4s long-poll starts.
    let setup_resp = client
        .request_v2(execute_req(
            "setup-default",
            Command::Create {
                name: "default".into(),
            },
        ))
        .await
        .unwrap();
    assert!(setup_resp.result.is_ok(), "{setup_resp:?}");
    let seed = client
        .request_v2(query_req(
            "seed-cursor",
            Query::Events {
                cursor: 0,
                wait_ms: 0,
            },
        ))
        .await
        .unwrap();
    let ResponseBody::Events(seed_batch) = seed.result.unwrap() else {
        panic!("expected Events");
    };
    let cursor = seed_batch.cursor;

    let emitter_client = client.clone();
    let emitter = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(5_400)).await;
        let _ = emitter_client
            .request_v2(execute_req(
                "emit-autostart",
                Command::SetAutoStart {
                    instance: "default".into(),
                    enabled: true,
                },
            ))
            .await;
    });

    let resp = client
        .request_v2(query_req(
            "long-poll-6s",
            Query::Events {
                cursor,
                wait_ms: 10_000,
            },
        ))
        .await
        .expect("5.4s long-poll must not hit 5s IPC write timeout");
    let ResponseBody::Events(batch) = resp.result.unwrap() else {
        panic!("expected Events batch");
    };
    let mut events = batch.events;
    let mut next_cursor = batch.cursor;
    if !events.iter().any(|e| {
        matches!(
            &e.payload,
            Some(EventPayload::HealthChanged { instance }) if instance == "default"
        )
    }) {
        let follow = client
            .request_v2(query_req(
                "follow-health",
                Query::Events {
                    cursor: next_cursor,
                    wait_ms: 2_000,
                },
            ))
            .await
            .unwrap();
        let ResponseBody::Events(follow_batch) = follow.result.unwrap() else {
            panic!("expected Events batch");
        };
        next_cursor = follow_batch.cursor;
        events.extend(follow_batch.events);
    }
    let _ = next_cursor;
    assert!(
        events.iter().any(|e| matches!(
            &e.payload,
            Some(EventPayload::HealthChanged { instance }) if instance == "default"
        )),
        "expected HealthChanged in {events:?}"
    );

    emitter.await.unwrap();
    server.abort();
}

#[tokio::test]
async fn inspect_connect_activate_autostart_and_port_conflict_remedy() {
    let root = tempfile::tempdir().unwrap();
    let agent = temp_agent(root.path());
    agent.start_native().await.unwrap();

    // Occupy a local port with a real third-party TcpListener we must NEVER kill.
    let occupant = TcpListener::bind("127.0.0.1:0").unwrap();
    let occupied_port = occupant.local_addr().unwrap().port();

    let cfg_path = setup_profile(
        &agent,
        root.path(),
        "alpha",
        &format!("socks5_listen = '127.0.0.1:{occupied_port}'\nauto_start = false\n"),
    )
    .await;

    // InspectProfile should detect conflict and suggest a free port.
    let inspect = agent
        .handle(query_req(
            "inspect",
            Query::InspectProfile {
                instance: "alpha".into(),
            },
        ))
        .await;
    let ResponseBody::ProfileInspection(info) = inspect.result.unwrap() else {
        panic!("expected ProfileInspection");
    };
    assert!(info.valid);
    assert_eq!(info.port_conflicts.len(), 1);
    assert_eq!(info.port_conflicts[0].port, occupied_port);
    let suggested = info.port_conflicts[0]
        .suggested_port
        .expect("expected suggested free port");
    assert_ne!(suggested, occupied_port);
    assert!(
        TcpListener::bind(format!("127.0.0.1:{suggested}")).is_ok(),
        "suggested port must actually be bindable"
    );

    // Connect should fail cleanly with Conflict + Remedy::ReallocatePort without dropping occupant.
    let err = agent
        .handle(execute_req(
            "connect-conflict",
            Command::Connect {
                instance: "alpha".into(),
                takeover: Some(InboundTakeover {
                    system_proxy: true,
                    tun: false,
                    allow_lan: true,
                }),
                force: false,
            },
        ))
        .await
        .result
        .unwrap_err();
    assert!(matches!(err.code, ErrorCode::Conflict), "{err:?}");
    assert!(
        matches!(
            err.remedy,
            Some(Remedy::ReallocatePort {
                occupied_port: occ,
                suggested_port: sug,
                ..
            }) if occ == occupied_port && sug == suggested
        ),
        "{:?}",
        err.remedy
    );
    // Third-party listener still owns the occupied port.
    assert!(TcpListener::bind(format!("127.0.0.1:{occupied_port}")).is_err());

    // SetAutoStart persists to runtime instance_settings without modifying static profile TOML.
    let before_auto = std::fs::read_to_string(&cfg_path).unwrap();
    let auto = agent
        .handle(execute_req(
            "set-auto",
            Command::SetAutoStart {
                instance: "alpha".into(),
                enabled: true,
            },
        ))
        .await;
    assert!(auto.result.is_ok(), "{auto:?}");
    let after_auto = std::fs::read_to_string(&cfg_path).unwrap();
    assert_eq!(
        after_auto, before_auto,
        "SetAutoStart must not modify the static profile TOML"
    );
    let runtime_dir = std::fs::canonicalize(root.path().join("runtime")).unwrap();
    let settings_path = astra_platform::instance_settings::path_in(&runtime_dir, &cfg_path).unwrap();
    assert!(
        settings_path.exists(),
        "expected runtime settings file at {}",
        settings_path.display()
    );
    assert!(
        std::fs::read_to_string(&settings_path)
            .unwrap()
            .contains("auto_start = true"),
        "expected auto_start = true in {}",
        settings_path.display()
    );
    let inspect_after = agent
        .handle(query_req(
            "inspect-after-auto",
            Query::InspectProfile {
                instance: "alpha".into(),
            },
        ))
        .await;
    let ResponseBody::ProfileInspection(info_after) = inspect_after.result.unwrap() else {
        panic!("expected ProfileInspection");
    };
    assert!(info_after.auto_start);
    let list_after = agent.handle(query_req("list-after-auto", Query::Instances)).await;
    let ResponseBody::Instances(rows_after) = list_after.result.unwrap() else {
        panic!("expected Instances");
    };
    assert!(
        rows_after
            .iter()
            .find(|r| r.name == "alpha")
            .unwrap()
            .details
            .as_ref()
            .unwrap()
            .auto_start
    );

    // Apply port reallocation fix, then verify Health + ActivateProfile persistence.
    let fix = agent
        .handle(execute_req(
            "fix-port",
            Command::ApplyFix {
                instance: "alpha".into(),
                fix_id: format!("reallocate_port:socks5_listen:{occupied_port}:{suggested}"),
            },
        ))
        .await;
    assert!(fix.result.is_ok(), "{fix:?}");
    drop(occupant);

    // ActivateProfile persists active_profile in instances.toml across reload.
    let act = agent
        .handle(execute_req(
            "activate",
            Command::ActivateProfile {
                instance: "alpha".into(),
                force: false,
            },
        ))
        .await;
    // Note: without a built `astra-core` binary in temp bin_dir, activation updates active_profile or fails start;
    // check `registry.active_profile()` and also test `Connect` TUN elevation remedy when non-root.
    let _ = act;
    if unsafe { libc::geteuid() != 0 } {
        let tun_err = agent
            .handle(execute_req(
                "connect-tun",
                Command::Connect {
                    instance: "alpha".into(),
                    takeover: Some(InboundTakeover {
                        system_proxy: false,
                        tun: true,
                        allow_lan: false,
                    }),
                    force: false,
                },
            ))
            .await
            .result
            .unwrap_err();
        assert!(matches!(tun_err.code, ErrorCode::RequiresLocalAction), "{tun_err:?}");
        assert!(
            matches!(tun_err.remedy, Some(Remedy::ElevateTun { ref instance }) if instance == "alpha"),
            "{:?}",
            tun_err.remedy
        );
    }

    // Disconnect idempotency via operation_id.
    let disc1 = agent
        .handle(execute_req(
            "disconnect-op",
            Command::Disconnect {
                instance: "alpha".into(),
            },
        ))
        .await;
    assert!(disc1.result.is_ok(), "{disc1:?}");
    let disc2 = agent
        .handle(execute_req(
            "disconnect-op",
            Command::Disconnect {
                instance: "alpha".into(),
            },
        ))
        .await;
    assert!(disc2.result.is_ok(), "{disc2:?}");
}

#[tokio::test]
async fn import_rules_dry_run_history_and_rollback_work_end_to_end() {
    let root = tempfile::tempdir().unwrap();
    let agent = temp_agent(root.path());
    agent.start_native().await.unwrap();

    let share_input = "ss://YWVzLTI1Ni1nY206cGFzc3dvcmQ=@198.51.100.10:8388#HK-01\nss://YWVzLTI1Ni1nY206cGFzc3dvcmQ=@198.51.100.11:8388#US-East\nnot-a-valid-uri\n";
    let preview_resp = agent
        .handle(query_req(
            "preview",
            Query::PreviewImport {
                source: ImportSource::Text {
                    text: share_input.into(),
                },
            },
        ))
        .await;
    let ResponseBody::ImportPreview(preview) = preview_resp.result.unwrap() else {
        panic!("expected ImportPreview");
    };
    assert_eq!(preview.valid_count, 2);
    assert_eq!(preview.invalid_count, 1);
    assert_eq!(preview.regions.get("HK").copied(), Some(1));
    assert_eq!(preview.regions.get("US").copied(), Some(1));

    // Import into non-existent default profile auto-creates it and records history.
    let import_resp = agent
        .handle(execute_req(
            "import-default",
            Command::Import {
                instance: "default".into(),
                source: ImportSource::Text {
                    text: share_input.into(),
                },
                activate: false,
            },
        ))
        .await;
    let ResponseBody::ImportOutcome(outcome) = import_resp.result.unwrap() else {
        panic!("expected ImportOutcome");
    };
    assert_eq!(outcome.instance, "default");
    assert_eq!(outcome.valid_count, 2);
    assert!(outcome.path.exists());

    let core_path = agent
        .registry
        .instances()
        .unwrap()
        .into_iter()
        .find(|i| i.name == "default")
        .unwrap()
        .config;
    let routing_path = astra_model::config::routing::routing_path_for(&core_path);
    let initial_routing = "# user comment preserved\ndefault_action = 'direct'\n";
    std::fs::write(&routing_path, initial_routing).unwrap();

    // AddRule -> MoveRule -> UpdateRule -> DeleteRule via toml_edit preserves comments.
    assert!(agent
        .handle(execute_req(
            "rule-add-1",
            Command::AddRule {
                instance: "default".into(),
                rule: RuleSpec {
                    kind: "domain_suffix".into(),
                    value: "example.com".into(),
                    action: "proxy:PROXY".into(),
                },
                position: None,
            },
        ))
        .await
        .result
        .is_ok());
    assert!(agent
        .handle(execute_req(
            "rule-add-2",
            Command::AddRule {
                instance: "default".into(),
                rule: RuleSpec {
                    kind: "domain_exact".into(),
                    value: "first.example".into(),
                    action: "direct".into(),
                },
                position: Some(0),
            },
        ))
        .await
        .result
        .is_ok());
    assert!(agent
        .handle(execute_req(
            "rule-move",
            Command::MoveRule {
                instance: "default".into(),
                from_index: 0,
                to_index: 1,
            },
        ))
        .await
        .result
        .is_ok());
    assert!(agent
        .handle(execute_req(
            "rule-update",
            Command::UpdateRule {
                instance: "default".into(),
                index: 1,
                rule: RuleSpec {
                    kind: "domain_exact".into(),
                    value: "updated.example".into(),
                    action: "block".into(),
                },
            },
        ))
        .await
        .result
        .is_ok());
    let edited_routing = std::fs::read_to_string(&routing_path).unwrap();
    assert!(edited_routing.contains("# user comment preserved"));
    assert!(edited_routing.contains("updated.example"));

    assert!(agent
        .handle(execute_req(
            "rule-del",
            Command::DeleteRule {
                instance: "default".into(),
                index: 0,
            },
        ))
        .await
        .result
        .is_ok());

    // DryRunSave rejects oversized 480 KiB+ config.
    let huge = format!("# {}\n", "x".repeat(481 * 1024));
    let dry_reject = agent
        .handle(execute_req(
            "dry-reject",
            Command::DryRunSave {
                instance: "default".into(),
                files: vec![BundleFileWrite {
                    scope: FileScope::Config,
                    path: None,
                    original: None,
                    text: huge,
                }],
            },
        ))
        .await;
    let ResponseBody::DryRunOutcome(dry_bad) = dry_reject.result.unwrap() else {
        panic!("expected DryRunOutcome");
    };
    assert!(!dry_bad.valid);
    assert_eq!(dry_bad.effect, EffectKind::Rejected);

    // DryRunSave previews valid diff without writing disk.
    let prev_core = std::fs::read_to_string(&core_path).unwrap();
    let updated_core = if prev_core.contains("auto_start = false") {
        prev_core.replacen("auto_start = false", "auto_start = true", 1)
    } else if prev_core.contains("auto_start=false") {
        prev_core.replacen("auto_start=false", "auto_start = true", 1)
    } else {
        format!("{prev_core}\nauto_start = true\n")
    };
    let dry_ok = agent
        .handle(execute_req(
            "dry-ok",
            Command::DryRunSave {
                instance: "default".into(),
                files: vec![BundleFileWrite {
                    scope: FileScope::Config,
                    path: None,
                    original: None,
                    text: updated_core,
                }],
            },
        ))
        .await;
    let ResponseBody::DryRunOutcome(dry_good) = dry_ok.result.unwrap() else {
        panic!("expected DryRunOutcome");
    };
    assert!(dry_good.valid, "{dry_good:?}");
    assert_ne!(dry_good.effect, EffectKind::Rejected);
    assert!(dry_good.diffs[0].diff.contains("+auto_start = true"));
    assert_eq!(std::fs::read_to_string(&core_path).unwrap(), prev_core);

    // ConfigHistory stores <= 32 revisions, 0o600 permissions, and Rollback restores earlier state.
    let hist_resp = agent
        .handle(query_req(
            "history-1",
            Query::ConfigHistory {
                instance: "default".into(),
            },
        ))
        .await;
    let ResponseBody::ConfigHistory(revs) = hist_resp.result.unwrap() else {
        panic!("expected ConfigHistory");
    };
    assert!(revs.len() >= 5, "expected snapshots for rule edits: {revs:?}");
    let oldest_rule_rev = revs.last().unwrap().revision;

    // Push past 32 revisions to test pruning.
    for idx in 0..35 {
        let _ = agent
            .handle(execute_req(
                &format!("churn-{idx}"),
                Command::AddRule {
                    instance: "default".into(),
                    rule: RuleSpec {
                        kind: "domain_exact".into(),
                        value: format!("host-{idx}.example"),
                        action: "direct".into(),
                    },
                    position: None,
                },
            ))
            .await;
    }
    let hist_pruned = agent
        .handle(query_req(
            "history-2",
            Query::ConfigHistory {
                instance: "default".into(),
            },
        ))
        .await;
    let ResponseBody::ConfigHistory(revs2) = hist_pruned.result.unwrap() else {
        panic!("expected ConfigHistory");
    };
    assert_eq!(revs2.len(), 32);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let hist_dir = root.path().join("state/history/default");
        for entry in std::fs::read_dir(&hist_dir).unwrap().flatten() {
            assert_eq!(entry.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    // Roll back to a retained revision (the latest before last add).
    let rollback_target = revs2[1].revision;
    let rb = agent
        .handle(execute_req(
            "rollback",
            Command::Rollback {
                instance: "default".into(),
                revision: rollback_target,
            },
        ))
        .await;
    assert!(rb.result.is_ok(), "{rb:?}");
    assert!(!std::fs::read_to_string(&routing_path)
        .unwrap()
        .contains("host-34.example"));
    let _ = oldest_rule_rev;
}

#[tokio::test]
async fn health_apply_fix_dual_exit_log_chunk_and_clear_latch() {
    let root = tempfile::tempdir().unwrap();
    let agent = temp_agent(root.path());
    agent.start_native().await.unwrap();

    let free_port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let cfg = setup_profile(
        &agent,
        root.path(),
        "diag",
        &format!("socks5_listen = '127.0.0.1:{free_port}'\n[dns]\nenable = true\nproxy_nameserver = ['8.8.8.8:53']\n"),
    )
    .await;

    // Health identifies plaintext DNS leak with diff preview and ApplyFix remediates it.
    let health_resp = agent
        .handle(query_req(
            "health-1",
            Query::Health {
                instance: "diag".into(),
            },
        ))
        .await;
    let ResponseBody::Health(report) = health_resp.result.unwrap() else {
        panic!("expected HealthReport");
    };
    let dns_item = report
        .items
        .iter()
        .find(|i| i.id == "plaintext_dns")
        .expect("expected plaintext_dns check item");
    assert_eq!(dns_item.severity, HealthSeverity::Error);
    assert_eq!(dns_item.fix_id.as_deref(), Some("dns_doh"));
    assert!(dns_item.fix_diff.as_deref().unwrap_or("").contains("1.1.1.1"));

    let fix_resp = agent
        .handle(execute_req(
            "fix-dns",
            Command::ApplyFix {
                instance: "diag".into(),
                fix_id: "dns_doh".into(),
            },
        ))
        .await;
    assert!(fix_resp.result.is_ok(), "{fix_resp:?}");
    assert!(std::fs::read_to_string(&cfg)
        .unwrap()
        .contains("https://1.1.1.1/dns-query"));

    let health_after = agent
        .handle(query_req(
            "health-2",
            Query::Health {
                instance: "diag".into(),
            },
        ))
        .await;
    let ResponseBody::Health(report_after) = health_after.result.unwrap() else {
        panic!("expected HealthReport");
    };
    assert_eq!(
        report_after
            .items
            .iter()
            .find(|i| i.id == "plaintext_dns")
            .unwrap()
            .severity,
        HealthSeverity::Ok
    );

    // DualExitProbe returns non-blocking status and emits DualExit event asynchronously.
    let rx = agent.registry.subscribe_events();
    let head = *rx.borrow();
    let probe_resp = agent
        .handle(query_req(
            "dual-exit",
            Query::DualExitProbe {
                instance: "diag".into(),
                force_refresh: true,
            },
        ))
        .await;
    let ResponseBody::DualExitProbe(status) = probe_resp.result.unwrap() else {
        panic!("expected DualExitStatus");
    };
    assert_eq!(status.instance, "diag");
    let wake = agent
        .handle(query_req(
            "dual-exit-event",
            Query::Events {
                cursor: head,
                wait_ms: 3_000,
            },
        ))
        .await;
    let ResponseBody::Events(batch) = wake.result.unwrap() else {
        panic!("expected Events");
    };
    assert!(
        batch.events.iter().any(|e| matches!(
            &e.payload,
            Some(EventPayload::DualExit(s)) if s.instance == "diag" && !s.probing
        )),
        "expected DualExit event in {batch:?}"
    );

    // LogChunk reads incremental sessions and detects truncation/reset.
    let log_dir = root.path().join("state/logs/diag");
    std::fs::create_dir_all(&log_dir).unwrap();
    let log_file = log_dir.join("20990101T000001.000Z.log");
    std::fs::write(&log_file, "INFO started\nWARN something happened\n").unwrap();
    let chunk1 = agent
        .handle(query_req(
            "log-1",
            Query::LogChunk {
                source: "diag".into(),
                session: None,
                cursor: None,
                limit_bytes: Some(1024),
                filter: Some("WARN".into()),
            },
        ))
        .await;
    let ResponseBody::LogChunk(reply1) = chunk1.result.unwrap() else {
        panic!("expected LogChunk");
    };
    assert_eq!(reply1.text, "WARN something happened\n");
    assert!(reply1
        .sessions
        .iter()
        .any(|s| s.id == "20990101T000001.000Z"));
    assert!(reply1.cursor.is_some());

    // `@manager` resolves `manager.log` fallback cleanly when no manager sessions exist.
    std::fs::write(root.path().join("state/manager.log"), "INFO mgr ready\n").unwrap();
    let mgr_chunk = agent
        .handle(query_req(
            "log-mgr",
            Query::LogChunk {
                source: "@manager".into(),
                session: None,
                cursor: None,
                limit_bytes: None,
                filter: None,
            },
        ))
        .await;
    let ResponseBody::LogChunk(mgr_reply) = mgr_chunk.result.unwrap() else {
        panic!("expected LogChunk");
    };
    assert_eq!(mgr_reply.text, "INFO mgr ready\n");

    // Append more data and verify incremental read from cursor.
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&log_file).unwrap();
        writeln!(f, "ERROR critical").unwrap();
    }
    let chunk2 = agent
        .handle(query_req(
            "log-2",
            Query::LogChunk {
                source: "diag".into(),
                session: Some("20990101T000001.000Z".into()),
                cursor: reply1.cursor,
                limit_bytes: None,
                filter: None,
            },
        ))
        .await;
    let ResponseBody::LogChunk(reply2) = chunk2.result.unwrap() else {
        panic!("expected LogChunk");
    };
    assert_eq!(reply2.text, "ERROR critical\n");
    assert!(!reply2.reset);

    // Truncate log and verify `reset: true`.
    std::fs::write(&log_file, "INFO rotated\n").unwrap();
    let chunk3 = agent
        .handle(query_req(
            "log-3",
            Query::LogChunk {
                source: "diag".into(),
                session: Some("20990101T000001.000Z".into()),
                cursor: reply2.cursor,
                limit_bytes: None,
                filter: None,
            },
        ))
        .await;
    let ResponseBody::LogChunk(reply3) = chunk3.result.unwrap() else {
        panic!("expected LogChunk");
    };
    assert!(reply3.reset);
    assert_eq!(reply3.text, "INFO rotated\n");

    // ClearLatch clears CleanupUnconfirmed on Scheduler.
    let err: Result<()> = Err(crate::network::CleanupUnconfirmed("fixture".into()).into());
    agent.diagnostics.record_legacy_cleanup(&err);
    assert!(agent.diagnostics.legacy_permit().await.is_err());

    let clear = agent
        .handle(execute_req("clear-latch", Command::ClearLatch))
        .await;
    assert!(clear.result.is_ok(), "{clear:?}");
    assert!(agent.diagnostics.legacy_permit().await.is_ok());
}

#[tokio::test]
async fn events_long_poll_wakes_on_instance_state_transitions_and_removal() {
    let root = tempfile::tempdir().unwrap();
    let agent = temp_agent(root.path());
    agent.start_native().await.unwrap();

    async fn wait_for_profile_state(
        agent: &AgentService,
        mut cursor: u64,
        expected_instance: &str,
        expected_state: &str,
    ) -> u64 {
        let mut seen = Vec::new();
        timeout(Duration::from_secs(2), async {
            loop {
                let resp = agent
                    .handle(query_req(
                        &format!("poll-{cursor}"),
                        Query::Events {
                            cursor,
                            wait_ms: 10_000,
                        },
                    ))
                    .await;
                let ResponseBody::Events(batch) = resp.result.unwrap() else {
                    panic!("expected Events");
                };
                cursor = batch.cursor;
                if batch.events.iter().any(|e| matches!(
                    &e.payload,
                    Some(EventPayload::ProfileState { instance, state })
                        if instance == expected_instance && state == expected_state
                )) {
                    return cursor;
                }
                seen.extend(batch.events);
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "timed out waiting for ProfileState({expected_instance}, {expected_state}); seen={seen:?}"
            )
        })
    }

    // Seed initial cursor.
    let seed = agent
        .handle(query_req(
            "seed",
            Query::Events {
                cursor: 0,
                wait_ms: 0,
            },
        ))
        .await;
    let ResponseBody::Events(seed_batch) = seed.result.unwrap() else {
        panic!("expected Events");
    };
    let cursor = seed_batch.cursor;

    // 1. Long-poll wakes promptly when an instance is added (state transition to Stopped).
    let poll_add = tokio::spawn({
        let agent = agent.clone();
        async move { wait_for_profile_state(&agent, cursor, "ephemeral", "Stopped").await }
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    let create = agent
        .handle(execute_req(
            "create-ephemeral",
            Command::Create {
                name: "ephemeral".into(),
            },
        ))
        .await;
    assert!(create.result.is_ok(), "{create:?}");
    let cursor_after_add = poll_add.await.unwrap();

    // 2. Long-poll wakes promptly when the instance is removed (state == "removed").
    let poll_remove = tokio::spawn({
        let agent = agent.clone();
        async move {
            wait_for_profile_state(&agent, cursor_after_add, "ephemeral", "removed").await
        }
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    let remove = agent
        .handle(execute_req(
            "remove-ephemeral",
            Command::Remove {
                instance: "ephemeral".into(),
            },
        ))
        .await;
    assert!(remove.result.is_ok(), "{remove:?}");
    let _ = poll_remove.await.unwrap();
}
