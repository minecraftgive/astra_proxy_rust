use super::*;
use serde_json::json;

fn memory() -> Registry {
    Registry::in_memory(MAX_EVENTS)
}

fn all_items(registry: &Registry, id: &str) -> Vec<NetworkResult> {
    let mut cursor = "0".to_owned();
    let mut items = Vec::new();
    loop {
        let page = registry.network_report(id, Some(&cursor)).unwrap();
        assert!(
            serde_json::to_vec(&Response::success(
                "request".into(),
                ResponseBody::NetworkReport(page.clone())
            ))
            .unwrap()
            .len()
                <= NETWORK_PAGE_BYTES
        );
        assert!(
            !page.has_more || page.cursor != cursor,
            "pagination stalled"
        );
        cursor = page.cursor.clone();
        items.extend(page.items);
        if !page.has_more {
            return items;
        }
    }
}

#[test]
fn clean_state_dir_starts_empty_without_creating_instances_file() {
    let dir = tempfile::tempdir().unwrap();
    let registry = Registry::open(dir.path(), 1024).unwrap();
    assert!(registry.instances().unwrap().is_empty());
    assert!(registry.servers().unwrap().is_empty());
    assert!(registry.tasks(10).unwrap().is_empty());
    assert!(!dir.path().join("instances.toml").exists());
}

#[test]
fn corrupt_or_unreadable_instances_file_fails_without_overwriting() {
    let invalid_cases: [(&str, &[u8]); 6] = [
        ("corrupt-toml", b"instances = ["),
        ("invalid-utf8", &[0xff, 0xfe, 0xfd]),
        (
            "unknown-field",
            b"[[instances]]\nname = 'core'\nkind = 'core'\nconfig = '/tmp/a.toml'\nextra = 1\n",
        ),
        (
            "reserved-name",
            b"[[instances]]\nname = 'manager'\nkind = 'core'\nconfig = '/tmp/a.toml'\n",
        ),
        (
            "duplicate-nocase",
            b"[[instances]]\nname = 'Edge'\nkind = 'core'\nconfig = '/tmp/a.toml'\n[[instances]]\nname = 'edge'\nkind = 'server'\nconfig = '/tmp/b.toml'\n",
        ),
        (
            "unsupported-kind",
            b"[[instances]]\nname = 'legacy'\nkind = 'proxy'\nconfig = '/tmp/a.toml'\n",
        ),
    ];
    for (label, bytes) in invalid_cases {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instances.toml");
        std::fs::write(&path, bytes).unwrap();
        let err = Registry::open(dir.path(), 1024)
            .err()
            .unwrap_or_else(|| panic!("{label}: expected Registry::open failure"));
        assert!(!format!("{err:#}").is_empty(), "{label}");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            bytes,
            "{label}: instances.toml must remain untouched on rejection"
        );
    }

    // Exceeding MAX_NON_SERVER_INSTANCES on disk must fail without modification.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("instances.toml");
    let mut over_limit = String::new();
    for idx in 0..=MAX_NON_SERVER_INSTANCES {
        over_limit.push_str(&format!(
            "[[instances]]\nname = 'p-{idx}'\nkind = 'core'\nconfig = '/tmp/p-{idx}.toml'\n"
        ));
    }
    std::fs::write(&path, &over_limit).unwrap();
    assert!(Registry::open(dir.path(), 1024).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), over_limit);

    // Directory at instances.toml fails cleanly.
    let dir_case = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir_case.path().join("instances.toml")).unwrap();
    assert!(Registry::open(dir_case.path(), 1024).is_err());

    #[cfg(unix)]
    {
        let sym_dir = tempfile::tempdir().unwrap();
        let target = sym_dir.path().join("target.toml");
        std::fs::write(&target, "instances = []\n").unwrap();
        std::os::unix::fs::symlink(&target, sym_dir.path().join("instances.toml")).unwrap();
        assert!(Registry::open(sym_dir.path(), 1024).is_err());
    }
}

#[test]
fn instances_persist_atomically_across_reopen_and_handle_write_errors() {
    let dir = tempfile::tempdir().unwrap();
    let registry = Registry::open(dir.path(), 1024).unwrap();
    let core = StoredInstance {
        name: "hk-core".into(),
        kind: CoreKind::Core,
        config: PathBuf::from("/etc/astra/hk.toml"),
        log_level: LogLevel::Debug,
    };
    registry.add_instance(core.clone()).unwrap();
    registry
        .add_server("srv-1", Path::new("/etc/astra/srv.toml"))
        .unwrap();
    assert!(dir.path().join("instances.toml").is_file());

    let core_id = registry.identity("hk-core").unwrap();
    let srv_id = registry.identity("srv-1").unwrap();
    assert_ne!(core_id, "hk-core");
    assert_eq!(registry.resolve(&core_id).unwrap(), "hk-core");
    assert_eq!(registry.resolve(&srv_id).unwrap(), "srv-1");

    registry
        .set_instance_config("hk-core", PathBuf::from("/etc/astra/hk-new.toml"))
        .unwrap();
    registry
        .set_instance_log_level("hk-core", LogLevel::Trace)
        .unwrap();
    registry
        .set_server_config("srv-1", Path::new("/etc/astra/srv-2.toml"))
        .unwrap();

    // Reopen from disk and confirm everything including deterministic identities matches.
    drop(registry);
    let reopened = Registry::open(dir.path(), 1024).unwrap();
    assert_eq!(reopened.identity("hk-core").unwrap(), core_id);
    assert_eq!(reopened.identity("srv-1").unwrap(), srv_id);
    assert_eq!(reopened.resolve(&core_id).unwrap(), "hk-core");
    assert_eq!(
        reopened.instances().unwrap(),
        vec![
            StoredInstance {
                name: "hk-core".into(),
                kind: CoreKind::Core,
                config: PathBuf::from("/etc/astra/hk-new.toml"),
                log_level: LogLevel::Trace,
            },
            StoredInstance {
                name: "srv-1".into(),
                kind: CoreKind::Server,
                config: PathBuf::from("/etc/astra/srv-2.toml"),
                log_level: LogLevel::Info,
            },
        ]
    );
    assert_eq!(reopened.instances_by_kind(CoreKind::Core).unwrap().len(), 1);
    assert_eq!(
        reopened.servers().unwrap(),
        vec![("srv-1".into(), PathBuf::from("/etc/astra/srv-2.toml"))]
    );

    // Block atomic replacement by replacing instances.toml with a directory;
    // failed writes must leave in-memory state unchanged.
    let expected_snapshot = reopened.instances().unwrap();
    let file_path = dir.path().join("instances.toml");
    std::fs::remove_file(&file_path).unwrap();
    std::fs::create_dir(&file_path).unwrap();
    assert!(reopened
        .add_instance(StoredInstance {
            name: "blocked".into(),
            kind: CoreKind::Core,
            config: PathBuf::from("/tmp/blocked.toml"),
            log_level: LogLevel::Info,
        })
        .is_err());
    assert!(reopened
        .set_instance_log_level("hk-core", LogLevel::Error)
        .is_err());
    assert!(reopened
        .set_instance_config("hk-core", PathBuf::from("/tmp/other.toml"))
        .is_err());
    assert!(reopened
        .set_server_config("srv-1", Path::new("/tmp/other-srv.toml"))
        .is_err());
    assert!(reopened.remove_instance("hk-core").is_err());
    assert!(reopened.remove_server("srv-1").is_err());
    assert_eq!(reopened.instances().unwrap(), expected_snapshot);

    // Restore file writability and verify removal forgets resolution.
    std::fs::remove_dir(&file_path).unwrap();
    reopened.remove_instance("hk-core").unwrap();
    assert_eq!(reopened.resolve(&core_id).unwrap(), core_id);
    reopened.remove_server("srv-1").unwrap();
    assert!(reopened.servers().unwrap().is_empty());
    assert_eq!(reopened.resolve(&srv_id).unwrap(), srv_id);
}

#[test]
fn instance_constraints_and_limits_preserve_typed_error_codes() {
    let registry = memory();
    let too_long = "x".repeat(25);
    for bad_name in [
        "",
        "manager",
        "management",
        "server-1",
        "bad/name",
        too_long.as_str(),
    ] {
        let error = registry
            .add_instance(StoredInstance {
                name: bad_name.into(),
                kind: CoreKind::Core,
                config: PathBuf::from("/tmp/p.toml"),
                log_level: LogLevel::Info,
            })
            .unwrap_err();
        assert!(matches!(
            crate::error::code(&error),
            ErrorCode::InvalidRequest
        ));
    }

    registry
        .add_instance(StoredInstance {
            name: "EdgeProxy".into(),
            kind: CoreKind::Core,
            config: PathBuf::from("/tmp/edge.toml"),
            log_level: LogLevel::Info,
        })
        .unwrap();
    for error in [
        registry
            .add_instance(StoredInstance {
                name: "edgeproxy".into(),
                kind: CoreKind::Core,
                config: PathBuf::from("/tmp/core2.toml"),
                log_level: LogLevel::Info,
            })
            .unwrap_err(),
        registry
            .add_server("EDGEPROXY", Path::new("/tmp/srv.toml"))
            .unwrap_err(),
    ] {
        assert!(matches!(crate::error::code(&error), ErrorCode::Conflict));
    }

    // 63 more non-server instances succeed (64 total), 65th fails with InvalidRequest.
    for idx in 1..MAX_NON_SERVER_INSTANCES {
        registry
            .add_instance(StoredInstance {
                name: format!("p-{idx}"),
                kind: CoreKind::Core,
                config: PathBuf::from(format!("/tmp/p-{idx}.toml")),
                log_level: LogLevel::Info,
            })
            .unwrap();
    }
    let over_limit = registry
        .add_instance(StoredInstance {
            name: "p-64".into(),
            kind: CoreKind::Core,
            config: PathBuf::from("/tmp/p-64.toml"),
            log_level: LogLevel::Info,
        })
        .unwrap_err();
    assert!(matches!(
        crate::error::code(&over_limit),
        ErrorCode::InvalidRequest
    ));
    // Server instances are not blocked by the 64 non-server cap.
    registry
        .add_server("srv-allowed", Path::new("/tmp/srv.toml"))
        .unwrap();
}

#[test]
fn malformed_request_ids_and_cursors_have_explicit_invalid_request_codes() {
    let registry = memory();
    for id in ["".to_owned(), "x".repeat(161)] {
        for error in [
            registry.begin(&id, "input").unwrap_err(),
            registry.begin_network(&id, "input").unwrap_err(),
            registry.network_existing(&id, "input").unwrap_err(),
        ] {
            assert!(matches!(
                crate::error::code(&error.context("input boundary")),
                ErrorCode::InvalidRequest
            ));
        }
    }
    assert!(registry.tasks(10).unwrap().is_empty());
    registry.begin_network("report", "input").unwrap();
    for cursor in ["garbage", "-1", "18446744073709551616"] {
        assert!(matches!(
            crate::error::code(&registry.events(Some(cursor), 10).unwrap_err()),
            ErrorCode::InvalidRequest
        ));
        assert!(matches!(
            crate::error::code(&registry.network_report("report", Some(cursor)).unwrap_err()),
            ErrorCode::InvalidRequest
        ));
    }
    assert!(matches!(
        crate::error::code(&registry.network_report("report", Some("1")).unwrap_err()),
        ErrorCode::InvalidRequest
    ));
    // A syntactically valid maximum event cursor cannot overflow resync checking.
    registry.events(Some(&i64::MAX.to_string()), 10).unwrap();
}

#[test]
fn missing_records_are_not_found() {
    let registry = memory();
    for error in [
        registry.task("absent").unwrap_err(),
        registry.network_report("absent", None).unwrap_err(),
        registry.instance("absent").unwrap_err(),
        registry.remove_instance("absent").unwrap_err(),
        registry
            .set_instance_config("absent", PathBuf::from("/tmp/x.toml"))
            .unwrap_err(),
        registry
            .set_instance_log_level("absent", LogLevel::Debug)
            .unwrap_err(),
        registry
            .set_server_config("absent", Path::new("/tmp/s.toml"))
            .unwrap_err(),
    ] {
        assert!(matches!(crate::error::code(&error), ErrorCode::NotFound));
    }
}

#[test]
fn operations_never_reexecute_reject_conflict_and_cap_at_256() {
    let registry = memory();
    assert!(registry.begin("op", "a").unwrap().is_none());
    assert!(matches!(
        registry.begin("op", "a").unwrap(),
        Some(ResponseBody::Task(_))
    ));
    assert!(matches!(
        crate::error::code(&registry.begin("op", "b").unwrap_err()),
        ErrorCode::Conflict
    ));
    let outcome = crate::save::outcome(SaveState::Applied, Some(true), Some(true), "保存完成");
    registry
        .finish(
            "op",
            Some(&ResponseBody::SaveOutcome(outcome.clone())),
            FinishOutcome::Complete,
        )
        .unwrap();
    let task = registry.task("op").unwrap();
    assert!(matches!(task.state, TaskState::Complete));
    assert_eq!(task.message, "保存完成");
    let Some(ResponseBody::SaveOutcome(replayed)) = registry.begin("op", "a").unwrap() else {
        panic!("saved outcome must be retained");
    };
    assert_eq!(replayed.message, "保存完成");

    // Keep an active (running) operation while adding 300 completed operations:
    // active operation must survive eviction and total tasks remain capped at MAX_OPERATIONS.
    assert!(registry.begin("active-op", "active").unwrap().is_none());
    for idx in 0..300 {
        let id = format!("done-{idx}");
        let fp = format!("fp-{idx}");
        assert!(registry.begin(&id, &fp).unwrap().is_none());
        registry.finish(&id, None, FinishOutcome::Complete).unwrap();
    }
    let all = registry.tasks(u16::MAX).unwrap();
    assert_eq!(all.len(), MAX_OPERATIONS);
    assert_eq!(all[0].id, "done-299");
    assert!(registry.task("active-op").is_ok());
    assert!(registry.task("done-0").is_err());
}

#[test]
fn typed_finish_state_survives_misleading_text_and_preserves_failed_idempotence() {
    let registry = memory();
    for (id, error, unknown) in [
        (
            "failed",
            anyhow::anyhow!("outcome unknown; not replayed"),
            false,
        ),
        (
            "unknown",
            crate::error::message(ErrorCode::OutcomeUnknown, "确认尚未收到"),
            true,
        ),
        (
            "save",
            crate::save::failed(
                SaveState::OutcomeUnknown,
                Some(true),
                None,
                "保存状态待确认",
            )
            .context("checkpoint"),
            true,
        ),
    ] {
        registry.begin(id, "input").unwrap();
        registry
            .finish(id, None, FinishOutcome::from_error(&error))
            .unwrap();
        let task = registry.task(id).unwrap();
        assert_eq!(matches!(task.state, TaskState::OutcomeUnknown), unknown);
        assert!(matches!(
            task.state,
            TaskState::Failed | TaskState::OutcomeUnknown
        ));
        assert_eq!(task.message, format!("{error:#}"));
        assert!(task.finished_ms.is_some());
        let before = registry.events(None, 100).unwrap().events.len();
        let Some(ResponseBody::Task(replayed)) = registry.begin(id, "input").unwrap() else {
            panic!("a terminal failed operation must not execute again");
        };
        assert_eq!(
            serde_json::to_value(replayed).unwrap(),
            serde_json::to_value(task).unwrap()
        );
        assert_eq!(registry.events(None, 100).unwrap().events.len(), before);
    }
}

#[test]
fn progress_events_decode_diagnostics_and_enforce_buffer_cap() {
    let dir = tempfile::tempdir().unwrap();
    // Requesting larger than MAX_EVENTS (2048) clamps to 2048.
    let registry = Registry::open(dir.path(), 50_000).unwrap();
    registry
        .event(
            Some("operation"),
            "diagnostics_event",
            r#"{"event":"started","total":1,"running_config":true}"#,
        )
        .unwrap();
    let batch = registry.events(None, 10).unwrap();
    let event = serde_json::to_value(&batch.events[0]).unwrap();
    assert_eq!(event["payload"]["type"], "diagnostics");
    assert_eq!(event["payload"]["data"]["event"], "started");
    assert_eq!(event["payload"]["data"]["total"], 1);
    let first_cursor = batch.cursor;

    for idx in 0..2500 {
        registry
            .event(None, "tick", &format!("event-{idx}"))
            .unwrap();
    }
    let mut collected = Vec::new();
    let mut cursor = None;
    loop {
        let page = registry.events(cursor.as_deref(), 256).unwrap();
        if page.events.is_empty() {
            break;
        }
        cursor = Some(page.cursor);
        collected.extend(page.events);
    }
    assert_eq!(collected.len(), MAX_EVENTS);
    assert!(
        registry
            .events(Some(&first_cursor), 10)
            .unwrap()
            .resync_required
    );
}

#[test]
fn network_fingerprint_is_checked_before_and_after_completion() {
    let registry = memory();
    assert!(registry.network_existing("op", "input").unwrap().is_none());
    registry.begin_network("op", "input").unwrap();
    for terminal in [false, true] {
        if terminal {
            registry
                .network_state("op", NetworkState::Cancelled, "Cancelled")
                .unwrap();
        }
        assert!(registry.network_existing("op", "input").unwrap().is_some());
        assert!(matches!(
            crate::error::code(&registry.network_existing("op", "changed").unwrap_err()),
            ErrorCode::Conflict
        ));
        assert!(matches!(
            crate::error::code(&registry.begin("op", "changed").unwrap_err()),
            ErrorCode::Conflict
        ));
    }
    assert!(registry
        .append_network("op", json!({"late": true}))
        .is_err());
    assert!(registry
        .network_state("op", NetworkState::Running, "Restart")
        .is_err());
    assert_eq!(
        registry.network_report("op", None).unwrap().state,
        NetworkState::Cancelled
    );
}

#[test]
fn network_admission_rolls_back_if_retention_cleanup_fails() {
    let registry = memory();
    registry.begin_network("old", "old-input").unwrap();
    registry
        .append_network("old", json!({"evidence": "retained"}))
        .unwrap();
    registry
        .network_state("old", NetworkState::Complete, "Completed")
        .unwrap();
    registry.set_network_updated_for_test("old", 0);
    registry.fail_network_prune_for_test(Some("fixture retention failure"));
    let error = registry.begin_network("new", "new-input").unwrap_err();
    assert!(error.to_string().contains("fixture retention failure"));
    assert!(registry
        .network_existing("new", "new-input")
        .unwrap()
        .is_none());
    assert!(registry.task("new").is_err());
    assert_eq!(registry.network_entry_for_test("old"), Some((false, 1)));
    registry.fail_network_prune_for_test(None);
    registry.begin_network("new", "new-input").unwrap();
    assert!(registry.network_report("old", None).unwrap().expired);
    assert_eq!(
        registry.network_report("new", None).unwrap().state,
        NetworkState::Queued
    );
}

#[test]
fn network_pages_are_bounded_and_resume_without_losing_results() {
    let registry = memory();
    registry.begin_network("pages", "input").unwrap();
    for index in 0..8 {
        registry
            .append_network("pages", json!({"index": index, "text": "答".repeat(6000)}))
            .unwrap();
    }
    let first = registry.network_report("pages", None).unwrap();
    assert!(first.has_more);
    let items = all_items(&registry, "pages");
    assert_eq!(items.len(), 8);
    for (index, item) in items.iter().enumerate() {
        assert_eq!(item.id, (index + 1).to_string());
        assert_eq!(item.data["index"], index);
    }
    let empty = registry.network_report("pages", Some("8")).unwrap();
    assert!(empty.items.is_empty());
    assert!(!empty.has_more);
    assert_eq!(empty.cursor, "8");
    registry
        .append_network("pages", json!({"index": 8}))
        .unwrap();
    let resumed = registry
        .network_report("pages", Some(&empty.cursor))
        .unwrap();
    assert_eq!(resumed.items.len(), 1);
    assert_eq!(resumed.items[0].id, "9");
    for cursor in ["-1", "invalid", "18446744073709551616", "10"] {
        assert!(registry.network_report("pages", Some(cursor)).is_err());
    }
}

#[test]
fn network_item_at_page_boundary_never_stalls_pagination() {
    let registry = memory();
    registry.begin_network("boundary", "input").unwrap();
    let item = NetworkResult {
        id: "1".into(),
        sampled_at_ms: now(),
        data: json!(""),
    };
    let overhead = serde_json::to_vec(&item).unwrap().len();
    let payload = "x".repeat(NETWORK_PAGE_BYTES - 4096 - overhead);
    registry.append_network("boundary", json!(payload)).unwrap();
    let report = registry.network_report("boundary", None).unwrap();
    assert!(report.truncated || report.items.len() == 1);
    assert!(!report.has_more || report.cursor != "0");
    all_items(&registry, "boundary");
}

#[test]
fn network_report_budget_marks_partial_and_retains_earlier_results() {
    let registry = memory();
    registry.begin_network("large", "input").unwrap();
    let data = json!({"data": "x".repeat(32 * 1024)});
    for _ in 0..80 {
        registry.append_network("large", data.clone()).unwrap();
    }
    let before = registry.network_report("large", None).unwrap();
    assert!(before.truncated);
    registry.append_network("large", json!("late")).unwrap();
    registry
        .network_state("large", NetworkState::Complete, "Completed")
        .unwrap();
    let report = registry.network_report("large", None).unwrap();
    assert_eq!(report.state, NetworkState::Partial);
    assert!(report.truncated);
    assert!(report.message.contains("truncated"));
    let items = all_items(&registry, "large");
    assert!(!items.is_empty() && items.len() < 80);
    assert!(items.iter().all(|item| item.data == data));
    assert!(registry.network_report_bytes_for_test("large").unwrap() <= NETWORK_REPORT_BYTES);
    assert!(matches!(
        registry.task("large").unwrap().state,
        TaskState::Failed
    ));
}

#[test]
fn source_truncation_marks_partial_after_retaining_available_record_chunks() {
    let registry = memory();
    registry.begin_network("dns-truncated", "input").unwrap();
    registry
        .append_network(
            "dns-truncated",
            json!({"event":"dns", "detail":{"kind":"response", "truncated":true}}),
        )
        .unwrap();
    registry
        .append_network(
            "dns-truncated",
            json!({"event":"dns", "detail":{"kind":"records", "records":[{"text":"retained evidence"}]}}),
        )
        .unwrap();
    registry.network_truncated("dns-truncated").unwrap();
    registry
        .network_state("dns-truncated", NetworkState::Complete, "Completed")
        .unwrap();
    let report = registry.network_report("dns-truncated", None).unwrap();
    assert!(report.truncated);
    assert_eq!(report.state, NetworkState::Partial);
    assert_eq!(report.items.len(), 2);
}

#[test]
fn network_events_only_reference_evidence_and_reserve_terminal_slot() {
    let registry = memory();
    registry.begin_network("events", "input").unwrap();
    registry
        .network_state("events", NetworkState::Running, "Running")
        .unwrap();
    for index in 0..400 {
        registry
            .append_network("events", json!({"secret_evidence": index}))
            .unwrap();
    }
    registry
        .network_state("events", NetworkState::Cancelled, "Cancelled")
        .unwrap();
    let events = registry.events(None, 256).unwrap().events;
    assert_eq!(events.len(), NETWORK_EVENT_COUNT);
    for event in &events {
        assert_eq!(event.kind, "network_progress");
        assert!(event.payload.is_none());
        assert!(!event.message.contains("secret_evidence"));
        assert!(serde_json::to_vec(event).unwrap().len() <= NETWORK_EVENT_BYTES);
        let message: serde_json::Value = serde_json::from_str(&event.message).unwrap();
        assert!(message["report_revision"].is_string());
        assert!(message["stage"].is_string());
    }
    let last: serde_json::Value = serde_json::from_str(&events.last().unwrap().message).unwrap();
    assert_eq!(last["stage"], "cancelled");
    assert_eq!(all_items(&registry, "events").len(), 400);
}

#[test]
fn network_event_lifetime_budget_survives_global_ring_eviction() {
    let registry = memory();
    registry.set_event_limit(64);
    registry.begin_network("ring", "input").unwrap();
    for index in 0..400 {
        registry
            .append_network("ring", json!({"index": index}))
            .unwrap();
        registry
            .event(None, "unrelated", "advance the global ring")
            .unwrap();
    }
    registry
        .network_state("ring", NetworkState::Complete, "Completed")
        .unwrap();
    assert_eq!(
        registry.network_event_count_for_test("ring"),
        Some(NETWORK_EVENT_COUNT)
    );
    let batch = registry.events(None, 256).unwrap();
    let diagnostic = batch
        .events
        .iter()
        .filter(|event| event.operation_id.as_deref() == Some("ring"))
        .collect::<Vec<_>>();
    assert_eq!(diagnostic.len(), 1);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&diagnostic[0].message).unwrap()["stage"],
        "complete"
    );
    assert_eq!(all_items(&registry, "ring").len(), 400);
}

#[test]
fn network_retention_removes_old_terminal_evidence_but_preserves_idempotency() {
    let registry = memory();
    registry.begin_network("active", "active-input").unwrap();
    for index in 0..NETWORK_RETENTION_COUNT + 2 {
        let id = format!("done-{index:02}");
        registry.begin_network(&id, &id).unwrap();
        registry
            .append_network(&id, json!({"index": index}))
            .unwrap();
        registry
            .network_state(&id, NetworkState::Complete, "Completed")
            .unwrap();
    }
    assert!(registry.retained_network_count_for_test() <= NETWORK_RETENTION_COUNT);
    let active = registry.network_report("active", None).unwrap();
    assert_eq!(active.state, NetworkState::Queued);
    assert!(!active.expired);
    let old = registry.network_report("done-00", None).unwrap();
    assert!(old.expired);
    assert_eq!(old.state, NetworkState::Complete);
    assert!(old.items.is_empty());
    assert!(!old.has_more);
    assert!(registry
        .network_existing("done-00", "done-00")
        .unwrap()
        .is_some());
    assert!(registry.network_existing("done-00", "changed").is_err());
    assert!(matches!(
        registry.begin("done-00", "done-00").unwrap(),
        Some(ResponseBody::Task(_))
    ));
    assert!(!registry
        .events(None, 256)
        .unwrap()
        .events
        .iter()
        .any(|event| event.operation_id.as_deref() == Some("done-00")));
}

#[test]
fn network_seven_day_retention_expires_only_terminal_data() {
    let registry = memory();
    for id in ["old", "active", "recent"] {
        registry.begin_network(id, id).unwrap();
        registry
            .append_network(id, json!({"retained": id}))
            .unwrap();
    }
    for id in ["old", "recent"] {
        registry
            .network_state(id, NetworkState::Complete, "Completed")
            .unwrap();
    }
    let old = astra_ipc::progress::now_ms() - NETWORK_RETENTION_MS - 1;
    registry.set_network_updated_for_test("old", old);
    registry.set_network_updated_for_test("active", old);
    registry.prune_network().unwrap();
    assert!(registry.network_report("old", None).unwrap().expired);
    assert!(!registry.network_report("active", None).unwrap().expired);
    assert!(!registry.network_report("recent", None).unwrap().expired);
    assert_eq!(all_items(&registry, "active").len(), 1);
    assert_eq!(all_items(&registry, "recent").len(), 1);
    assert!(registry.network_existing("old", "old").unwrap().is_some());
}

#[test]
fn network_retention_cursor_gap_reports_resync_even_with_older_events_present() {
    let registry = memory();
    registry
        .event(None, "unrelated", "retain this older event")
        .unwrap();
    let cursor = registry.events(None, 1).unwrap().cursor;
    registry.begin_network("expire", "input").unwrap();
    registry
        .append_network("expire", json!({"answer": "private"}))
        .unwrap();
    registry
        .network_state("expire", NetworkState::Complete, "Completed")
        .unwrap();
    registry
        .event(None, "unrelated", "retain this newer event")
        .unwrap();
    registry.set_network_updated_for_test("expire", 0);
    registry.prune_network().unwrap();
    let batch = registry.events(Some(&cursor), 256).unwrap();
    assert!(batch.resync_required);
    assert_eq!(batch.events.len(), 1);
    assert_eq!(batch.events[0].message, "retain this newer event");
    assert!(
        !registry
            .events(Some(&batch.cursor), 256)
            .unwrap()
            .resync_required
    );
}

#[test]
fn network_aggregate_budget_includes_evidence_events_and_preserves_active_work() {
    let registry = memory();
    registry.begin_network("active", "active").unwrap();
    for id in ["older", "newer"] {
        registry.begin_network(id, id).unwrap();
        registry
            .append_network(id, json!({"retained": id}))
            .unwrap();
        registry
            .network_state(id, NetworkState::Complete, "Completed")
            .unwrap();
    }
    registry.set_network_bytes_for_test("active", NETWORK_RETENTION_BYTES / 2);
    registry.set_network_bytes_for_test("older", NETWORK_RETENTION_BYTES / 2);
    registry.set_network_updated_for_test("older", astra_ipc::progress::now_ms().saturating_sub(1));
    registry.prune_network().unwrap();
    assert!(registry.network_report("older", None).unwrap().expired);
    assert!(!registry.network_report("active", None).unwrap().expired);
    assert!(!registry.network_report("newer", None).unwrap().expired);
}

#[test]
fn network_states_keep_the_strict_legacy_task_shape() {
    let registry = memory();
    for state in [
        NetworkState::Running,
        NetworkState::Complete,
        NetworkState::Partial,
        NetworkState::Failed,
        NetworkState::Cancelled,
        NetworkState::Interrupted,
    ] {
        let id = format!("{state:?}");
        registry.begin_network(&id, &id).unwrap();
        registry.network_state(&id, state, "status").unwrap();
        let value = serde_json::to_value(registry.task(&id).unwrap()).unwrap();
        let mut keys: Vec<_> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["finished_ms", "id", "message", "started_ms", "state"]
        );
        let expected = match state {
            NetworkState::Running => "running",
            NetworkState::Complete => "complete",
            NetworkState::Interrupted => "outcome_unknown",
            _ => "failed",
        };
        assert_eq!(value["state"], expected);
        serde_json::from_value::<Task>(value.clone()).unwrap();
        let mut extended = value;
        extended["network_state"] = json!(state);
        assert!(serde_json::from_value::<Task>(extended).is_err());
    }
}
