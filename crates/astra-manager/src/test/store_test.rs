use super::*;
fn memory() -> Store {
    Store::open(Path::new(":memory:")).unwrap()
}
#[test]
fn contention_has_a_bounded_wait_and_does_not_accept_or_replay_the_write() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("management.sqlite");
    let store = Store::open(&path).unwrap();
    let timeout_ms: u64 = store
        .db
        .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
        .unwrap();
    assert_eq!(timeout_ms, BUSY_TIMEOUT.as_millis() as u64);
    let blocker = Connection::open(&path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = std::time::Instant::now();
    let error = store.begin("blocked-operation", "input").unwrap_err();
    let elapsed = started.elapsed();
    assert_eq!(
        error
            .downcast_ref::<rusqlite::Error>()
            .unwrap()
            .sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy)
    );
    assert!(
        elapsed >= BUSY_TIMEOUT && elapsed < BUSY_TIMEOUT + Duration::from_secs(5),
        "busy wait was {elapsed:?}"
    );
    blocker.execute_batch("ROLLBACK").unwrap();
    assert!(store.task("blocked-operation").is_err());
    assert!(store.begin("blocked-operation", "input").unwrap().is_none());
    assert!(matches!(
        store.begin("blocked-operation", "input").unwrap(),
        Some(ResponseBody::Task(_))
    ));
}
#[test]
fn corrupt_startup_explains_recovery_and_preserves_database_and_sidecars() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("management.sqlite");
    let files = [
        (path.clone(), b"not a SQLite database".as_slice()),
        (
            directory.path().join("management.sqlite-wal"),
            b"retained WAL evidence".as_slice(),
        ),
        (
            directory.path().join("management.sqlite-shm"),
            b"retained SHM evidence".as_slice(),
        ),
    ];
    for (file, bytes) in &files {
        std::fs::write(file, bytes).unwrap();
    }
    let error = Store::open(&path).err().unwrap();
    let message = format!("{error:#}");
    assert!(
        message.contains("corrupt or invalid")
            && message.contains("-wal")
            && message.contains("-shm")
            && message.contains("No automatic repair")
    );
    assert_eq!(
        error
            .downcast_ref::<rusqlite::Error>()
            .unwrap()
            .sqlite_error_code(),
        Some(rusqlite::ErrorCode::NotADatabase)
    );
    for (file, bytes) in files {
        let actual = std::fs::read(&file).unwrap();
        assert!(
            actual == bytes,
            "{} changed: expected {} bytes, found {} bytes",
            file.display(),
            bytes.len(),
            actual.len()
        );
    }
    std::fs::write(&path, b"SQLite format").unwrap();
    assert!(
        Store::open(&path).is_err(),
        "truncated nonempty header was accepted"
    );
    assert!(std::fs::read(&path).unwrap() == b"SQLite format");
}
#[test]
fn header_preflight_accepts_new_empty_memory_and_active_wal_databases() {
    let directory = tempfile::tempdir().unwrap();
    let new = directory.path().join("new.sqlite");
    drop(Store::open(&new).unwrap());
    let empty = directory.path().join("empty.sqlite");
    std::fs::write(&empty, b"").unwrap();
    drop(Store::open(&empty).unwrap());
    drop(memory());
    let path = directory.path().join("active.sqlite");
    let keeper = Connection::open(&path).unwrap();
    keeper.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE retained(value TEXT); INSERT INTO retained VALUES('in active WAL');").unwrap();
    assert!(directory.path().join("active.sqlite-wal").is_file());
    let store = Store::open(&path).unwrap();
    let value: String = store
        .db
        .query_row("SELECT value FROM retained", [], |row| row.get(0))
        .unwrap();
    assert_eq!(value, "in active WAL");
}
#[test]
fn failed_or_uncertain_updates_never_become_successful_tasks() {
    use astra_management::updates::{
        UpdateIntent, UpdateOperation, UpdatePhase, UpdateRequest, UpdateStatus,
    };
    for (phase, expected) in [
        (UpdatePhase::Failed, "failed"),
        (UpdatePhase::NeedsRecovery, "needs_recovery"),
        (UpdatePhase::Uncertain, "outcome_unknown"),
    ] {
        let store = memory();
        store.begin("update", "fingerprint").unwrap();
        let status = UpdateStatus {
            operation: Some(UpdateOperation {
                request: UpdateRequest {
                    operation_id: "update".into(),
                    intent: UpdateIntent::Stage {
                        package: "package.tar.gz".into(),
                    },
                },
                phase,
                before_directory: "before".into(),
                target_directory: None,
                release_id: None,
                runtime_committed: false,
                next_launch_saved: false,
                pending_record_saved: false,
                participants: vec![],
                uncertain_preparations: vec![],
                error: Some("verification failed".into()),
                updated_at_ms: 1,
            }),
            ..Default::default()
        };
        store
            .finish(
                "update",
                Some(&ResponseBody::UpdateStatus(Box::new(status))),
                FinishOutcome::Complete,
            )
            .unwrap();
        let task = serde_json::to_value(store.task("update").unwrap()).unwrap();
        assert_eq!(task["state"], expected);
        assert_eq!(task["message"], "verification failed");
        assert_eq!(
            store.events(None, 10).unwrap().events.last().unwrap().kind,
            "operation_failed"
        );
    }
}
#[test]
fn progress_events_expose_objects_instead_of_nested_json_strings() {
    let store = memory();
    store
        .event(
            Some("operation"),
            "nettool_event",
            r#"{"Ping":{"sequence":"9007199254740993"}}"#,
        )
        .unwrap();
    let events = store.events(None, 10).unwrap();
    let event = serde_json::to_value(&events.events[0]).unwrap();
    assert_eq!(event["payload"]["type"], "net_tool");
    assert_eq!(
        event["payload"]["data"]["Ping"]["sequence"],
        "9007199254740993"
    );
    assert_eq!(event["message"], "Network probe progress");
}
#[test]
fn installation_progress_events_carry_typed_steps_and_byte_counts() {
    let store = memory();
    let payload = crate::install::progress_payload(astra_update::installation::InstallProgress {
        step: astra_update::installation::InstallStep::Copying,
        current: 512,
        total: 2048,
    });
    store
        .event(
            Some("install"),
            "installation_event",
            &serde_json::to_string(&payload).unwrap(),
        )
        .unwrap();
    let events = store.events(None, 10).unwrap();
    let event = serde_json::to_value(&events.events[0]).unwrap();
    assert_eq!(event["payload"]["type"], "installation");
    assert_eq!(event["payload"]["data"]["step"], "copying");
    assert_eq!(event["payload"]["data"]["step_index"], 1);
    assert_eq!(event["payload"]["data"]["step_count"], 5);
    assert_eq!(event["payload"]["data"]["current"], "512");
    assert_eq!(event["payload"]["data"]["total"], "2048");
    assert_eq!(event["message"], "Installation progress");
}
#[test]
fn operation_route_cannot_change_agents() {
    let store = memory();
    store.route("op", "a", "request1", "forwarding").unwrap();
    assert!(matches!(
        crate::error::code(
            &store
                .route("op", "b", "request2", "forwarding")
                .unwrap_err()
        ),
        ErrorCode::Conflict
    ));
    let agent: String = store
        .db
        .query_row(
            "SELECT agent_id FROM controller_routes WHERE operation_id='op'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(agent, "a");
    store.route("op", "a", "request3", "responded").unwrap();
}
#[test]
fn operations_never_reexecute_and_reject_changed_identity() {
    let s = memory();
    assert!(s.begin("op", "a").unwrap().is_none());
    assert!(matches!(
        s.begin("op", "a").unwrap(),
        Some(ResponseBody::Task(_))
    ));
    assert!(s.begin("op", "b").is_err());
    s.finish(
        "op",
        Some(&ResponseBody::Done {
            message: "done".into(),
        }),
        FinishOutcome::Complete,
    )
    .unwrap();
    assert!(matches!(
        s.begin("op", "a").unwrap(),
        Some(ResponseBody::Done { .. })
    ));
}
#[test]
fn stale_frontend_cannot_replace_or_discard_newer_draft() {
    let s = memory();
    let d = s
        .open_draft(
            "d".into(),
            Document {
                instance: "i".into(),
                path: "a.toml".into(),
                text: "a=1".into(),
                revision: "base".into(),
                kind: InstanceKind::Proxy,
            },
        )
        .unwrap();
    let mut newer = d.clone();
    newer.text = "a=2".into();
    s.replace_draft(newer, "0").unwrap();
    assert!(s.replace_draft(d, "0").is_err());
    assert!(s.discard("d", "0").is_err());
    assert_eq!(s.draft("d").unwrap().text, "a=2");
}
#[test]
fn malformed_or_future_drafts_are_rejected_without_replacement() {
    let store = memory();
    let document = Document {
        instance: "i".into(),
        path: "a.toml".into(),
        text: "a=1".into(),
        revision: "base".into(),
        kind: InstanceKind::Proxy,
    };
    let draft = store.open_draft("d".into(), document.clone()).unwrap();
    let mut future = serde_json::to_value(draft).unwrap();
    future["future_field"] = serde_json::json!(true);
    for original in [
        "{broken".to_owned(),
        serde_json::to_string(&future).unwrap(),
    ] {
        store
            .db
            .execute("UPDATE drafts SET body=?1 WHERE id='d'", [&original])
            .unwrap();
        assert!(store.open_draft("d".into(), document.clone()).is_err());
        let retained: String = store
            .db
            .query_row("SELECT body FROM drafts WHERE id='d'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(retained, original);
    }
}
#[test]
fn future_database_version_is_rejected_before_schema_changes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("management.sqlite");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA user_version=99; CREATE TABLE future_state(value TEXT); INSERT INTO future_state VALUES('retain');").unwrap();
    drop(db);
    let original = std::fs::read(&path).unwrap();
    assert!(Store::open(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn schema_v3_migrates_legacy_servers_table_and_removes_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("management.sqlite");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE operations(id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, task TEXT NOT NULL, response TEXT);
         CREATE TABLE drafts(id TEXT PRIMARY KEY, revision INTEGER NOT NULL, body TEXT NOT NULL);
         CREATE TABLE events(sequence INTEGER PRIMARY KEY AUTOINCREMENT, operation_id TEXT, kind TEXT NOT NULL, message TEXT NOT NULL, timestamp_ms TEXT NOT NULL);
         CREATE TABLE servers(name TEXT PRIMARY KEY, config TEXT NOT NULL);
         CREATE TABLE identities(name TEXT PRIMARY KEY,id TEXT NOT NULL UNIQUE);
         CREATE TABLE controller_agents(id TEXT PRIMARY KEY,body TEXT NOT NULL);
         CREATE TABLE controller_snapshots(id TEXT PRIMARY KEY,body TEXT NOT NULL);
         CREATE TABLE controller_routes(operation_id TEXT PRIMARY KEY,agent_id TEXT NOT NULL,request_id TEXT NOT NULL,state TEXT NOT NULL,updated_ms TEXT NOT NULL);
         INSERT INTO servers(name, config) VALUES('z-srv', '/tmp/z.toml'), ('a-srv', '/tmp/a.toml');
         INSERT INTO identities(name, id) VALUES('a-srv', 'uuid-a');
         PRAGMA user_version=2;",
    )
    .unwrap();
    drop(db);

    let store = Store::open(&path).unwrap();
    let version: u32 = store
        .db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 3);
    let legacy_exists: bool = store
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='servers')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!legacy_exists);
    assert_eq!(
        store.servers().unwrap(),
        vec![
            ("a-srv".into(), PathBuf::from("/tmp/a.toml")),
            ("z-srv".into(), PathBuf::from("/tmp/z.toml")),
        ]
    );
    assert_eq!(
        store.instances_by_kind(CoreKind::Server).unwrap(),
        vec![
            StoredInstance {
                name: "a-srv".into(),
                kind: CoreKind::Server,
                config: PathBuf::from("/tmp/a.toml"),
                log_level: LogLevel::Info,
            },
            StoredInstance {
                name: "z-srv".into(),
                kind: CoreKind::Server,
                config: PathBuf::from("/tmp/z.toml"),
                log_level: LogLevel::Info,
            },
        ]
    );
    assert_eq!(store.identity("a-srv").unwrap(), "uuid-a");
}

#[test]
fn unified_instance_crud_bindings_and_cascade_cleanup() {
    let store = memory();
    let version: u32 = store
        .db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 3);

    let proxy = StoredInstance {
        name: "hk-proxy".into(),
        kind: CoreKind::Proxy,
        config: PathBuf::from("/etc/astra/hk.toml"),
        log_level: LogLevel::Debug,
    };
    let rule = StoredInstance {
        name: "main-rule".into(),
        kind: CoreKind::Rule,
        config: PathBuf::from("/etc/astra/rule.toml"),
        log_level: LogLevel::Route,
    };
    store.add_instance(proxy.clone()).unwrap();
    store.add_instance(rule.clone()).unwrap();
    store
        .add_server("srv-1", Path::new("/etc/astra/srv.toml"))
        .unwrap();

    assert_eq!(
        store.instances().unwrap(),
        vec![
            proxy.clone(),
            rule.clone(),
            StoredInstance {
                name: "srv-1".into(),
                kind: CoreKind::Server,
                config: PathBuf::from("/etc/astra/srv.toml"),
                log_level: LogLevel::Info,
            },
        ]
    );
    assert_eq!(
        store.instances_by_kind(CoreKind::Proxy).unwrap(),
        vec![proxy.clone()]
    );
    assert_eq!(
        store.instances_by_kind(CoreKind::Rule).unwrap(),
        vec![rule.clone()]
    );
    assert_eq!(store.instance("hk-proxy").unwrap(), proxy);

    store
        .set_instance_config("hk-proxy", PathBuf::from("/etc/astra/hk-new.toml"))
        .unwrap();
    store
        .set_instance_log_level("hk-proxy", LogLevel::Trace)
        .unwrap();
    let updated = store.instance("hk-proxy").unwrap();
    assert_eq!(updated.config, PathBuf::from("/etc/astra/hk-new.toml"));
    assert_eq!(updated.log_level, LogLevel::Trace);

    store
        .set_start_bindings("hk-proxy", vec!["main-rule".into(), "main-rule".into()])
        .unwrap();
    let mut expected_bindings = BTreeMap::new();
    expected_bindings.insert("hk-proxy".into(), vec!["main-rule".into()]);
    assert_eq!(store.start_bindings().unwrap(), expected_bindings);

    let rule_id = store.identity("main-rule").unwrap();
    assert_eq!(store.resolve(&rule_id).unwrap(), "main-rule");
    store.remove_instance("main-rule").unwrap();
    assert_eq!(store.resolve(&rule_id).unwrap(), rule_id);
    assert!(store.start_bindings().unwrap().is_empty());

    let srv_id = store.identity("srv-1").unwrap();
    store
        .set_server_config("srv-1", Path::new("/etc/astra/srv-2.toml"))
        .unwrap();
    assert_eq!(
        store.servers().unwrap(),
        vec![("srv-1".into(), PathBuf::from("/etc/astra/srv-2.toml"))]
    );
    store.remove_server("srv-1").unwrap();
    assert!(store.servers().unwrap().is_empty());
    assert_eq!(store.resolve(&srv_id).unwrap(), srv_id);
}

#[test]
fn migrate_legacy_registry_is_idempotent_and_defers_when_empty() {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join("config");
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&state_dir).unwrap();
    let store = Store::open(&state_dir.join("management.sqlite")).unwrap();

    // Empty database with no legacy files does not mark migration completed yet.
    assert!(!store
        .migrate_legacy_registry(config_dir.clone(), state_dir.clone())
        .unwrap());
    let marked: bool = store
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM migrations WHERE name='legacy_instances_v1')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!marked);

    // Writing instances.toml afterwards still migrates cleanly.
    let toml_text = r#"
[[instances]]
name = "rule-main"
kind = "rule"
config = "/tmp/rule.toml"

[[instances]]
name = "proxy-us"
kind = "proxy"
config = "/tmp/us.toml"

[log_levels]
rule-main = "warn"
proxy-us = "debug"

[start_bindings]
proxy-us = ["rule-main", "missing-target", "rule-main"]
missing-source = ["rule-main"]
"#;
    let runtime_json = r#"{"log_levels":{"proxy-us":"trace"}}"#;
    std::fs::write(config_dir.join("instances.toml"), toml_text).unwrap();
    std::fs::write(state_dir.join("runtime.json"), runtime_json).unwrap();

    assert!(store
        .migrate_legacy_registry(config_dir.clone(), state_dir.clone())
        .unwrap());
    // Second run is an idempotent no-op.
    assert!(!store
        .migrate_legacy_registry(config_dir.clone(), state_dir.clone())
        .unwrap());

    assert_eq!(
        store.instances().unwrap(),
        vec![
            StoredInstance {
                name: "rule-main".into(),
                kind: CoreKind::Rule,
                config: PathBuf::from("/tmp/rule.toml"),
                // runtime.json is present, so its log_levels map is authoritative.
                log_level: LogLevel::Info,
            },
            StoredInstance {
                name: "proxy-us".into(),
                kind: CoreKind::Proxy,
                config: PathBuf::from("/tmp/us.toml"),
                log_level: LogLevel::Trace,
            },
        ]
    );
    let mut expected_bindings = BTreeMap::new();
    expected_bindings.insert("proxy-us".into(), vec!["rule-main".into()]);
    assert_eq!(store.start_bindings().unwrap(), expected_bindings);

    // Identities were generated for migrated instances.
    let id_count: i64 = store
        .db
        .query_row("SELECT COUNT(*) FROM identities", [], |row| row.get(0))
        .unwrap();
    assert_eq!(id_count, 2);

    // Legacy files remain untouched on disk.
    assert_eq!(
        std::fs::read_to_string(config_dir.join("instances.toml")).unwrap(),
        toml_text
    );
    assert_eq!(
        std::fs::read_to_string(state_dir.join("runtime.json")).unwrap(),
        runtime_json
    );
}

#[test]
fn migrate_legacy_registry_is_fail_closed_on_invalid_input_or_collision() {
    for (toml_text, json_text, pre_seed_server) in [
        // Unknown TOML field
        ("unknown_key = true\n", None, false),
        // Server entry in instances.toml
        (
            "[[instances]]\nname = 'srv'\nkind = 'server'\nconfig = '/tmp/s.toml'\n",
            None,
            false,
        ),
        // Reserved instance name
        (
            "[[instances]]\nname = 'server-1'\nkind = 'proxy'\nconfig = '/tmp/p.toml'\n",
            None,
            false,
        ),
        // Case-insensitive duplicate inside instances.toml
        (
            "[[instances]]\nname = 'ProxyA'\nkind = 'proxy'\nconfig = '/tmp/a.toml'\n\n[[instances]]\nname = 'proxya'\nkind = 'proxy'\nconfig = '/tmp/b.toml'\n",
            None,
            false,
        ),
        // Invalid runtime.json
        (
            "[[instances]]\nname = 'proxy-a'\nkind = 'proxy'\nconfig = '/tmp/a.toml'\n",
            Some("{not json"),
            false,
        ),
        // Collision with existing row in instances table
        (
            "[[instances]]\nname = 'Edge'\nkind = 'proxy'\nconfig = '/tmp/a.toml'\n",
            None,
            true,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join("config");
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();
        let store = Store::open(&state_dir.join("management.sqlite")).unwrap();
        if pre_seed_server {
            store.add_server("edge", Path::new("/tmp/edge.toml")).unwrap();
        }
        std::fs::write(config_dir.join("instances.toml"), toml_text).unwrap();
        if let Some(json) = json_text {
            std::fs::write(state_dir.join("runtime.json"), json).unwrap();
        }

        assert!(store
            .migrate_legacy_registry(config_dir.clone(), state_dir.clone())
            .is_err());

        let expected_count = usize::from(pre_seed_server);
        assert_eq!(store.instances().unwrap().len(), expected_count);
        assert!(store.start_bindings().unwrap().is_empty());
        let marked: bool = store
            .db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM migrations WHERE name='legacy_instances_v1')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!marked);
    }
}
