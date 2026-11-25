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
fn failed_updates_never_become_successful_tasks() {
    use astra_ipc::management::updates::{
        UpdateIntent, UpdateOperation, UpdatePhase, UpdateRequest, UpdateStatus,
    };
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
            phase: UpdatePhase::Failed,
            target_directory: None,
            release_id: None,
            pending_record_saved: false,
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
    assert_eq!(task["state"], "failed");
    assert_eq!(task["message"], "verification failed");
    assert_eq!(
        store.events(None, 10).unwrap().events.last().unwrap().kind,
        "operation_failed"
    );
}
#[test]
fn progress_events_expose_objects_instead_of_nested_json_strings() {
    let store = memory();
    store
        .event(
            Some("operation"),
            "diagnostics_event",
            r#"{"event":"started","total":1,"running_config":true}"#,
        )
        .unwrap();
    let events = store.events(None, 10).unwrap();
    let event = serde_json::to_value(&events.events[0]).unwrap();
    assert_eq!(event["payload"]["type"], "diagnostics");
    assert_eq!(event["payload"]["data"]["event"], "started");
    assert_eq!(event["payload"]["data"]["total"], 1);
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
                kind: InstanceKind::Core,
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
        kind: InstanceKind::Core,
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
fn schema_v4_migrates_legacy_servers_table_and_removes_it() {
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
    assert_eq!(version, 4);
    let legacy_exists: bool = store
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='servers')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!legacy_exists);
    let bindings_exists: bool = store
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='instance_start_bindings')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!bindings_exists);
    assert!(store
        .db
        .execute(
            "INSERT INTO instances(name, kind, config, log_level, created_at_ms) VALUES('bad-proxy', 'proxy', '/tmp/p.toml', 'info', '1')",
            [],
        )
        .is_err());
    assert!(store
        .db
        .execute(
            "INSERT INTO instances(name, kind, config, log_level, created_at_ms) VALUES('bad-rule', 'rule', '/tmp/r.toml', 'info', '1')",
            [],
        )
        .is_err());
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
fn unified_instance_crud_and_cascade_cleanup() {
    let store = memory();
    let version: u32 = store
        .db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 4);

    let bindings_exists: bool = store
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='instance_start_bindings')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!bindings_exists);

    let core = StoredInstance {
        name: "hk-core".into(),
        kind: CoreKind::Core,
        config: PathBuf::from("/etc/astra/hk.toml"),
        log_level: LogLevel::Debug,
    };
    store.add_instance(core.clone()).unwrap();
    store
        .add_server("srv-1", Path::new("/etc/astra/srv.toml"))
        .unwrap();

    assert_eq!(
        store.instances().unwrap(),
        vec![
            core.clone(),
            StoredInstance {
                name: "srv-1".into(),
                kind: CoreKind::Server,
                config: PathBuf::from("/etc/astra/srv.toml"),
                log_level: LogLevel::Info,
            },
        ]
    );
    assert_eq!(
        store.instances_by_kind(CoreKind::Core).unwrap(),
        vec![core.clone()]
    );
    assert_eq!(store.instance("hk-core").unwrap(), core);

    store
        .set_instance_config("hk-core", PathBuf::from("/etc/astra/hk-new.toml"))
        .unwrap();
    store
        .set_instance_log_level("hk-core", LogLevel::Trace)
        .unwrap();
    let updated = store.instance("hk-core").unwrap();
    assert_eq!(updated.config, PathBuf::from("/etc/astra/hk-new.toml"));
    assert_eq!(updated.log_level, LogLevel::Trace);

    let core_id = store.identity("hk-core").unwrap();
    assert_eq!(store.resolve(&core_id).unwrap(), "hk-core");
    store.remove_instance("hk-core").unwrap();
    assert_eq!(store.resolve(&core_id).unwrap(), core_id);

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

fn create_v3_database(path: &Path, sql: &str) {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE operations(id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, task TEXT NOT NULL, response TEXT);
         CREATE TABLE drafts(id TEXT PRIMARY KEY, revision INTEGER NOT NULL, body TEXT NOT NULL);
         CREATE TABLE events(sequence INTEGER PRIMARY KEY AUTOINCREMENT, operation_id TEXT, kind TEXT NOT NULL, message TEXT NOT NULL, timestamp_ms TEXT NOT NULL);
         CREATE TABLE identities(name TEXT PRIMARY KEY, id TEXT NOT NULL UNIQUE);
         CREATE TABLE migrations(name TEXT PRIMARY KEY, applied_at_ms TEXT NOT NULL);
         CREATE TABLE instances (
             name TEXT PRIMARY KEY,
             kind TEXT NOT NULL CHECK (kind IN ('proxy', 'rule', 'server')),
             config TEXT NOT NULL,
             log_level TEXT NOT NULL DEFAULT 'info'
                 CHECK (log_level IN ('error', 'warn', 'info', 'debug', 'trace', 'route')),
             position INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE instance_start_bindings (
             instance_name TEXT NOT NULL REFERENCES instances(name) ON DELETE CASCADE,
             target_name TEXT NOT NULL REFERENCES instances(name) ON DELETE CASCADE,
             position INTEGER NOT NULL,
             PRIMARY KEY (instance_name, target_name)
         );",
    )
    .unwrap();
    db.execute_batch(sql).unwrap();
    db.execute_batch("PRAGMA user_version=3;").unwrap();
}

#[test]
fn legacy_v3_database_with_proxy_rule_or_bindings_is_rejected_without_modification() {
    for (label, seed_sql) in [
        (
            "proxy-instance",
            "INSERT INTO instances VALUES('p1', 'proxy', '/tmp/p.toml', 'info', 0);",
        ),
        (
            "rule-instance",
            "INSERT INTO instances VALUES('r1', 'rule', '/tmp/r.toml', 'info', 0);",
        ),
        (
            "start-bindings",
            "INSERT INTO instances VALUES('s1', 'server', '/tmp/s1.toml', 'info', 0);
             INSERT INTO instances VALUES('s2', 'server', '/tmp/s2.toml', 'info', 1);
             INSERT INTO instance_start_bindings VALUES('s1', 's2', 0);",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(format!("{label}.sqlite"));
        create_v3_database(&path, seed_sql);
        let original = std::fs::read(&path).unwrap();
        let error = Store::open(&path)
            .err()
            .unwrap_or_else(|| panic!("{label}: expected Store::open failure"));
        let message = format!("{error:#}");
        assert!(
            message.contains("astra-convert merge-legacy"),
            "{label}: unexpected message: {message}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            original,
            "{label}: database file must remain untouched on rejection"
        );
    }
}

#[test]
fn schema_v3_server_only_migrates_to_v4_and_drops_bindings_table() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("server-only-v3.sqlite");
    create_v3_database(
        &path,
        "INSERT INTO instances VALUES('srv-1', 'server', '/tmp/srv-1.toml', 'warn', 42);
         INSERT INTO identities VALUES('srv-1', 'id-srv-1');",
    );

    let store = Store::open(&path).unwrap();
    let version: u32 = store
        .db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 4);
    let bindings_exists: bool = store
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='instance_start_bindings')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!bindings_exists);
    assert_eq!(
        store.instances().unwrap(),
        vec![StoredInstance {
            name: "srv-1".into(),
            kind: CoreKind::Server,
            config: PathBuf::from("/tmp/srv-1.toml"),
            log_level: LogLevel::Warn,
        }]
    );
    assert!(store
        .db
        .execute(
            "INSERT INTO instances VALUES('p1', 'proxy', '/tmp/p.toml', 'info', 0)",
            [],
        )
        .is_err());
    assert!(store
        .db
        .execute(
            "INSERT INTO instances VALUES('r1', 'rule', '/tmp/r.toml', 'info', 0)",
            [],
        )
        .is_err());
    store
        .add_instance(StoredInstance {
            name: "core-1".into(),
            kind: CoreKind::Core,
            config: PathBuf::from("/tmp/core-1.toml"),
            log_level: LogLevel::Info,
        })
        .unwrap();
}
