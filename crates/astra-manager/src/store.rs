//! Durable operation identities and revision-checked drafts, owned by the executing agent.
use anyhow::{Context, Result};
mod network;
use astra_management::v2::*;
use astra_model::{logging::LogLevel, CoreKind};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

// Pin rusqlite's current default rather than depend on a changeable library policy.
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_NON_SERVER_INSTANCES: usize = 64;
const LEGACY_MIGRATION_NAME: &str = "legacy_instances_v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredInstance {
    pub name: String,
    pub kind: CoreKind,
    pub config: PathBuf,
    pub log_level: LogLevel,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyRegistry {
    #[serde(default)]
    instances: Vec<LegacyInstance>,
    #[serde(default)]
    log_levels: HashMap<String, LogLevel>,
    #[serde(default)]
    start_bindings: HashMap<String, Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyInstance {
    name: String,
    kind: CoreKind,
    config: PathBuf,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyRuntimeState {
    #[serde(default)]
    log_levels: HashMap<String, LogLevel>,
}

struct ImmediateTx<'a>(&'a Connection, bool);

impl<'a> ImmediateTx<'a> {
    fn begin(db: &'a Connection) -> Result<Self> {
        db.execute_batch("BEGIN IMMEDIATE")?;
        Ok(Self(db, false))
    }

    fn commit(mut self) -> Result<()> {
        self.0.execute_batch("COMMIT")?;
        self.1 = true;
        Ok(())
    }
}

impl Drop for ImmediateTx<'_> {
    fn drop(&mut self) {
        if !self.1 {
            let _ = self.0.execute_batch("ROLLBACK");
        }
    }
}

fn kind_str(kind: CoreKind) -> &'static str {
    match kind {
        CoreKind::Proxy => "proxy",
        CoreKind::Rule => "rule",
        CoreKind::Server => "server",
    }
}

fn parse_kind(value: &str) -> Result<CoreKind> {
    match value {
        "proxy" => Ok(CoreKind::Proxy),
        "rule" => Ok(CoreKind::Rule),
        "server" => Ok(CoreKind::Server),
        other => anyhow::bail!("unsupported instance kind in database: {other}"),
    }
}

fn parse_log_level(value: &str) -> Result<LogLevel> {
    value
        .parse::<LogLevel>()
        .map_err(|error| anyhow::anyhow!("unsupported log level in database ({value}): {error}"))
}

fn validate_instance_name(name: &str) -> Result<()> {
    anyhow::ensure!(
        !name.is_empty()
            && name.len() <= 24
            && !name.eq_ignore_ascii_case("manager")
            && !name.eq_ignore_ascii_case("management")
            && !name.to_ascii_lowercase().starts_with("server-")
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'),
        crate::error::message(
            ErrorCode::InvalidRequest,
            "instance name must contain 1..24 ASCII letters, digits, dash or underscore; manager, management and server-* are reserved"
        )
    );
    Ok(())
}

fn row_to_stored_instance(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<StoredInstance>> {
    let name: String = row.get(0)?;
    let kind_raw: String = row.get(1)?;
    let config_raw: String = row.get(2)?;
    let level_raw: String = row.get(3)?;
    Ok((|| {
        Ok(StoredInstance {
            name,
            kind: parse_kind(&kind_raw)?,
            config: PathBuf::from(config_raw),
            log_level: parse_log_level(&level_raw)?,
        })
    })())
}

/// The caller's confirmed completion disposition, independent of display text.
#[derive(Debug, Clone)]
pub enum FinishOutcome {
    Complete,
    Failed(String),
    OutcomeUnknown(String),
}

impl FinishOutcome {
    pub(crate) fn from_error(error: &anyhow::Error) -> Self {
        let message = format!("{error:#}");
        if matches!(crate::error::code(error), ErrorCode::OutcomeUnknown) {
            Self::OutcomeUnknown(message)
        } else {
            Self::Failed(message)
        }
    }
}

fn missing_row(error: rusqlite::Error, message: &'static str) -> anyhow::Error {
    if matches!(error, rusqlite::Error::QueryReturnedNoRows) {
        crate::error::classified(ErrorCode::NotFound, error.into()).context(message)
    } else {
        error.into()
    }
}

fn operation_id(id: &str) -> Result<()> {
    anyhow::ensure!(
        !id.is_empty() && id.len() <= 160,
        crate::error::message(ErrorCode::InvalidRequest, "invalid operation ID")
    );
    Ok(())
}

fn draft_revision(revision: &str) -> Result<i64> {
    let revision = revision
        .parse::<i64>()
        .map_err(|error| crate::error::classified(ErrorCode::InvalidRequest, error.into()))
        .context("invalid draft revision")?;
    anyhow::ensure!(
        revision >= 0,
        crate::error::message(ErrorCode::InvalidRequest, "invalid draft revision")
    );
    Ok(revision)
}

// A clearly invalid nonempty header can be rejected without letting SQLite
// reconstruct an existing WAL index. Empty/new databases and active WALs are
// valid startup cases; deeper validation remains SQLite's responsibility.
fn preflight_header(path: &Path) -> Result<()> {
    use std::io::Read;
    if path == Path::new(":memory:") {
        return Ok(());
    }
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut header = Vec::with_capacity(16);
    file.take(16).read_to_end(&mut header)?;
    if !header.is_empty() && header != b"SQLite format 3\0" {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_NOTADB),
            Some("invalid or truncated SQLite database header; database and sidecars were not opened for writing".into()),
        ).into());
    }
    Ok(())
}

pub struct Store {
    db: Connection,
    event_limit: usize,
}
impl Store {
    pub fn set_event_limit(&mut self, limit: usize) {
        self.event_limit = limit.clamp(64, 100000);
    }
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_inner(path).map_err(|error| {
            let code = error.chain().find_map(|cause|
                cause.downcast_ref::<rusqlite::Error>().and_then(|error| error.sqlite_error_code()));
            let guidance = match code {
                Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase) =>
                    "SQLite reports a corrupt or invalid management database. Stop programs using this state directory, copy the database together with any -wal and -shm files, then inspect the copy or restore a verified matching backup. No automatic repair or replacement was attempted",
                Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) =>
                    "Management database is locked after bounded lock waiting. Check for another process using this state directory; retry startup after its transaction ends. Do not delete the database, -wal or -shm files",
                _ => "Management database startup failed. Retain the database and any -wal and -shm files together for inspection; no automatic repair or replacement was attempted",
            };
            error.context(format!("{guidance}: {}", path.display()))
        })
    }
    fn open_inner(path: &Path) -> Result<Self> {
        preflight_header(path)?;
        let mut db = Connection::open(path)?;
        db.busy_timeout(BUSY_TIMEOUT)?;
        // Failed startup must not checkpoint or remove recovery sidecars while
        // unwinding. Restore normal close/checkpoint behavior only after ready.
        db.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )?;
        let version: u32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        anyhow::ensure!(
            matches!(version, 0 | 2 | 3),
            "Unsupported management database version {version}; database is retained unchanged"
        );
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;",
        )?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS operations(id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, task TEXT NOT NULL, response TEXT);
             CREATE TABLE IF NOT EXISTS drafts(id TEXT PRIMARY KEY, revision INTEGER NOT NULL, body TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS events(sequence INTEGER PRIMARY KEY AUTOINCREMENT, operation_id TEXT, kind TEXT NOT NULL, message TEXT NOT NULL, timestamp_ms TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS identities(name TEXT PRIMARY KEY,id TEXT NOT NULL UNIQUE);
             CREATE TABLE IF NOT EXISTS controller_agents(id TEXT PRIMARY KEY,body TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS controller_snapshots(id TEXT PRIMARY KEY,body TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS controller_routes(operation_id TEXT PRIMARY KEY,agent_id TEXT NOT NULL,request_id TEXT NOT NULL,state TEXT NOT NULL,updated_ms TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS instances (
                 name       TEXT PRIMARY KEY,
                 kind       TEXT NOT NULL CHECK (kind IN ('proxy', 'rule', 'server')),
                 config     TEXT NOT NULL,
                 log_level  TEXT NOT NULL DEFAULT 'info'
                            CHECK (log_level IN ('error', 'warn', 'info', 'debug', 'trace', 'route')),
                 position   INTEGER NOT NULL DEFAULT 0
             );
             CREATE UNIQUE INDEX IF NOT EXISTS idx_instances_name_nocase ON instances(name COLLATE NOCASE);
             CREATE TABLE IF NOT EXISTS instance_start_bindings (
                 instance_name TEXT NOT NULL REFERENCES instances(name) ON DELETE CASCADE,
                 target_name   TEXT NOT NULL REFERENCES instances(name) ON DELETE CASCADE,
                 position      INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (instance_name, target_name)
             );
             CREATE TABLE IF NOT EXISTS migrations (
                 name          TEXT PRIMARY KEY,
                 applied_at_ms TEXT NOT NULL
             );",
        )?;
        let has_servers: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='servers')",
            [],
            |row| row.get(0),
        )?;
        if has_servers {
            let mut stmt = tx.prepare("SELECT name, config FROM servers ORDER BY name")?;
            let rows: Vec<(String, String)> = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?;
            drop(stmt);
            let base_pos: i64 = tx.query_row(
                "SELECT COALESCE(MAX(position) + 1, 0) FROM instances",
                [],
                |row| row.get(0),
            )?;
            for (idx, (name, config)) in rows.into_iter().enumerate() {
                tx.execute(
                    "INSERT INTO instances(name, kind, config, log_level, position) VALUES(?1, 'server', ?2, 'info', ?3)",
                    params![name, config, base_pos + idx as i64],
                )?;
            }
            tx.execute("DROP TABLE servers", [])?;
        }
        tx.execute_batch("PRAGMA user_version = 3;")?;
        tx.commit()?;
        let store = Self {
            db,
            event_limit: 10000,
        };
        let mut query = store
            .db
            .prepare("SELECT id,task FROM operations WHERE response IS NULL")?;
        let pending: Vec<(String, String)> = query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        drop(query);
        for (id, text) in pending {
            let mut task: Task = serde_json::from_str(&text)?;
            task.state = TaskState::OutcomeUnknown;
            task.message = "Agent restarted before recording an outcome; inspect runtime before any new operation".into();
            store.db.execute(
                "UPDATE operations SET task=?2 WHERE id=?1",
                params![id, serde_json::to_string(&task)?],
            )?;
        }
        store.initialize_network()?;
        store.db.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            false,
        )?;
        Ok(store)
    }
    pub fn begin(&self, id: &str, fingerprint: &str) -> Result<Option<ResponseBody>> {
        operation_id(id)?;
        let previous: Option<(String, String, Option<String>)> = self
            .db
            .query_row(
                "SELECT fingerprint,task,response FROM operations WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((previous, task, response)) = previous {
            anyhow::ensure!(
                previous == fingerprint,
                crate::error::message(
                    ErrorCode::Conflict,
                    "operation ID already identifies different input"
                )
            );
            return Ok(Some(match response {
                Some(text) => serde_json::from_str(&text)?,
                None => ResponseBody::Task(serde_json::from_str(&task)?),
            }));
        }
        let task = Task {
            id: id.into(),
            state: TaskState::Running,
            message: "Executing".into(),
            started_ms: now(),
            finished_ms: None,
        };
        self.db.execute(
            "INSERT INTO operations(id,fingerprint,task) VALUES(?1,?2,?3)",
            params![id, fingerprint, serde_json::to_string(&task)?],
        )?;
        self.event(Some(id), "operation_started", "Operation started")?;
        Ok(None)
    }
    pub fn finish(
        &self,
        id: &str,
        result: Option<&ResponseBody>,
        outcome: FinishOutcome,
    ) -> Result<()> {
        let mut task = self.task(id)?;
        let error = match outcome {
            FinishOutcome::Complete => {
                task.state = TaskState::Complete;
                None
            }
            FinishOutcome::Failed(message) => {
                task.state = TaskState::Failed;
                Some(message)
            }
            FinishOutcome::OutcomeUnknown(message) => {
                task.state = TaskState::OutcomeUnknown;
                Some(message)
            }
        };
        task.message = error.clone().unwrap_or_else(|| match result {
            Some(ResponseBody::Draft(draft)) => draft
                .last_save
                .as_ref()
                .map(|save| save.message.clone())
                .unwrap_or_else(|| "Completed".into()),
            _ => "Completed".into(),
        });
        if let Some(ResponseBody::UpdateStatus(status)) = result {
            if let Some(operation) = &status.operation {
                use astra_management::updates::UpdatePhase;
                task.state = match operation.phase {
                    UpdatePhase::Failed => TaskState::Failed,
                    UpdatePhase::NeedsRecovery => TaskState::NeedsRecovery,
                    UpdatePhase::Uncertain => TaskState::OutcomeUnknown,
                    _ => task.state,
                };
                task.message = operation
                    .error
                    .clone()
                    .unwrap_or_else(|| operation.phase.label().into());
            }
        }
        task.finished_ms = Some(now());
        // Failed operations also record a terminal result, so identical IDs never execute again.
        let response = result
            .cloned()
            .unwrap_or_else(|| ResponseBody::Task(task.clone()));
        self.db.execute(
            "UPDATE operations SET task=?2,response=?3 WHERE id=?1",
            params![
                id,
                serde_json::to_string(&task)?,
                serde_json::to_string(&response)?
            ],
        )?;
        self.event(
            Some(id),
            if error.is_some()
                || matches!(
                    task.state,
                    TaskState::Failed | TaskState::NeedsRecovery | TaskState::OutcomeUnknown
                )
            {
                "operation_failed"
            } else {
                "operation_complete"
            },
            &task.message,
        )?;
        Ok(())
    }
    pub fn task(&self, id: &str) -> Result<Task> {
        let value: String = self
            .db
            .query_row("SELECT task FROM operations WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .map_err(|error| missing_row(error, "operation not found"))?;
        Ok(serde_json::from_str(&value)?)
    }
    pub fn identity(&self, name: &str) -> Result<String> {
        self.db.execute(
            "INSERT OR IGNORE INTO identities(name,id) VALUES(?1,?2)",
            params![name, uuid::Uuid::new_v4().to_string()],
        )?;
        Ok(self
            .db
            .query_row("SELECT id FROM identities WHERE name=?1", [name], |r| {
                r.get(0)
            })?)
    }
    pub fn resolve(&self, reference: &str) -> Result<String> {
        Ok(self
            .db
            .query_row(
                "SELECT name FROM identities WHERE id=?1 OR name=?1",
                [reference],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_else(|| reference.to_owned()))
    }
    pub fn forget_identity(&self, name: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM identities WHERE name=?1", [name])?;
        Ok(())
    }
    pub fn tasks(&self, limit: u16) -> Result<Vec<Task>> {
        let mut query = self
            .db
            .prepare("SELECT task FROM operations ORDER BY rowid DESC LIMIT ?1")?;
        let rows = query
            .query_map([limit.clamp(1, 256)], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|text| Ok(serde_json::from_str(&text)?))
            .collect()
    }
    pub fn event(&self, id: Option<&str>, kind: &str, message: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO events(operation_id,kind,message,timestamp_ms) VALUES(?1,?2,?3,?4)",
            params![id, kind, message, now()],
        )?;
        self.db.execute(
            "DELETE FROM events WHERE sequence < (SELECT COALESCE(MAX(sequence),0)-?1 FROM events)",
            [self.event_limit as i64],
        )?;
        Ok(())
    }
    pub fn events(&self, after: Option<&str>, limit: u16) -> Result<EventBatch> {
        let after = after
            .unwrap_or("0")
            .parse::<i64>()
            .map_err(|error| crate::error::classified(ErrorCode::InvalidRequest, error.into()))
            .context("invalid event cursor")?;
        anyhow::ensure!(
            after >= 0,
            crate::error::message(ErrorCode::InvalidRequest, "invalid event cursor")
        );
        let floor: i64 =
            self.db
                .query_row("SELECT floor FROM event_retention WHERE id=1", [], |r| {
                    r.get(0)
                })?;
        let first: i64 =
            self.db
                .query_row("SELECT COALESCE(MIN(sequence),0) FROM events", [], |r| {
                    r.get(0)
                })?;
        let mut query=self.db.prepare("SELECT sequence,operation_id,kind,message,timestamp_ms FROM events WHERE sequence>?1 ORDER BY sequence LIMIT ?2")?;
        let mut events = query
            .query_map(params![after, limit.clamp(1, 256)], |r| {
                Ok(Event {
                    sequence: r.get::<_, i64>(0)?.to_string(),
                    operation_id: r.get(1)?,
                    kind: r.get(2)?,
                    message: r.get(3)?,
                    payload: None,
                    timestamp_ms: r.get(4)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        // SQLite retains the original record format; the public contract carries
        // structured event data rather than JSON embedded inside a text field.
        for event in &mut events {
            event.payload = match event.kind.as_str() {
                "diagnostics_event" => Some(EventPayload::Diagnostics(serde_json::from_str(
                    &event.message,
                )?)),
                "nettool_event" => {
                    Some(EventPayload::NetTool(serde_json::from_str(&event.message)?))
                }
                "installation_event" => Some(EventPayload::Installation(serde_json::from_str(
                    &event.message,
                )?)),
                _ => None,
            };
            if event.payload.is_some() {
                event.message = match event.kind.as_str() {
                    "diagnostics_event" => "Diagnostic progress",
                    "installation_event" => "Installation progress",
                    _ => "Network probe progress",
                }
                .into();
            }
        }
        let cursor = events
            .last()
            .map_or_else(|| after.to_string(), |e| e.sequence.clone());
        Ok(EventBatch {
            events,
            cursor,
            resync_required: after > 0 && (first > after.saturating_add(1) || after < floor),
        })
    }
    pub fn draft(&self, id: &str) -> Result<Draft> {
        let text: String = self
            .db
            .query_row("SELECT body FROM drafts WHERE id=?1", [id], |r| r.get(0))
            .map_err(|error| missing_row(error, "draft not found"))?;
        Ok(serde_json::from_str(&text)?)
    }
    pub fn open_draft(&self, id: String, doc: Document) -> Result<Draft> {
        anyhow::ensure!(
            !id.is_empty() && id.len() <= 160,
            crate::error::message(ErrorCode::InvalidRequest, "invalid draft ID")
        );
        let previous: Option<String> = self
            .db
            .query_row("SELECT body FROM drafts WHERE id=?1", [&id], |row| {
                row.get(0)
            })
            .optional()?;
        if let Some(text) = previous {
            let existing: Draft = serde_json::from_str(&text)
                .context("Saved draft cannot be read; original record is retained")?;
            anyhow::ensure!(
                existing.instance == doc.instance && existing.path == doc.path,
                crate::error::message(ErrorCode::Conflict, "draft belongs to another document")
            );
            return Ok(existing);
        }
        let draft = Draft {
            last_save: None,
            id,
            instance: doc.instance,
            path: doc.path,
            original: doc.text.clone(),
            text: doc.text,
            revision: "0".into(),
            source_revision: doc.revision,
            kind: doc.kind,
        };
        self.db.execute(
            "INSERT INTO drafts(id,revision,body) VALUES(?1,0,?2)",
            params![draft.id, serde_json::to_string(&draft)?],
        )?;
        Ok(draft)
    }
    pub fn replace_draft(&self, mut draft: Draft, expected: &str) -> Result<Draft> {
        let previous = draft_revision(expected)?;
        draft.revision = previous
            .checked_add(1)
            .ok_or_else(|| {
                crate::error::message(ErrorCode::InvalidRequest, "draft revision overflow")
            })?
            .to_string();
        let changed = self.db.execute(
            "UPDATE drafts SET revision=?2,body=?3 WHERE id=?1 AND revision=?4",
            params![
                draft.id,
                draft.revision.parse::<i64>()?,
                serde_json::to_string(&draft)?,
                previous
            ],
        )?;
        anyhow::ensure!(
            changed == 1,
            crate::error::message(ErrorCode::Conflict, "draft changed in another frontend")
        );
        Ok(draft)
    }
    pub fn discard(&self, id: &str, revision: &str) -> Result<()> {
        let count = self.db.execute(
            "DELETE FROM drafts WHERE id=?1 AND revision=?2",
            params![id, draft_revision(revision)?],
        )?;
        anyhow::ensure!(
            count == 1,
            crate::error::message(ErrorCode::Conflict, "draft changed or was already removed")
        );
        Ok(())
    }
    pub fn servers(&self) -> Result<Vec<(String, std::path::PathBuf)>> {
        let mut query = self
            .db
            .prepare("SELECT name,config FROM instances WHERE kind='server' ORDER BY name")?;
        let rows = query
            .query_map([], |r| {
                Ok((r.get(0)?, std::path::PathBuf::from(r.get::<_, String>(1)?)))
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    }
    pub fn add_server(&self, name: &str, path: &Path) -> Result<()> {
        anyhow::ensure!(
            !name.is_empty(),
            crate::error::message(ErrorCode::InvalidRequest, "server name cannot be empty")
        );
        let tx = ImmediateTx::begin(&self.db)?;
        let exists: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM instances WHERE name = ?1 COLLATE NOCASE)",
            [name],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            !exists,
            crate::error::message(ErrorCode::Conflict, "instance name already exists")
        );
        let position: i64 = self.db.query_row(
            "SELECT COALESCE(MAX(position) + 1, 0) FROM instances",
            [],
            |row| row.get(0),
        )?;
        self.db.execute(
            "INSERT INTO instances(name,kind,config,log_level,position) VALUES(?1,'server',?2,'info',?3)",
            params![name, path.to_string_lossy(), position],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn remove_server(&self, name: &str) -> Result<()> {
        let tx = ImmediateTx::begin(&self.db)?;
        let deleted = self.db.execute(
            "DELETE FROM instances WHERE name=?1 AND kind='server'",
            [name],
        )?;
        if deleted > 0 {
            self.db
                .execute("DELETE FROM identities WHERE name=?1", [name])?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn set_server_config(&self, name: &str, path: &Path) -> Result<()> {
        anyhow::ensure!(
            self.db.execute(
                "UPDATE instances SET config=?2 WHERE name=?1 AND kind='server'",
                params![name, path.to_string_lossy()]
            )? == 1,
            crate::error::message(ErrorCode::NotFound, "server not found")
        );
        Ok(())
    }
    pub fn instances(&self) -> Result<Vec<StoredInstance>> {
        let mut query = self.db.prepare(
            "SELECT name, kind, config, log_level FROM instances ORDER BY position ASC, name ASC",
        )?;
        let rows = query
            .query_map([], row_to_stored_instance)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.into_iter().collect()
    }
    pub fn instances_by_kind(&self, kind: CoreKind) -> Result<Vec<StoredInstance>> {
        let mut query = self.db.prepare(
            "SELECT name, kind, config, log_level FROM instances WHERE kind=?1 ORDER BY position ASC, name ASC",
        )?;
        let rows = query
            .query_map([kind_str(kind)], row_to_stored_instance)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.into_iter().collect()
    }
    pub fn instance(&self, name: &str) -> Result<StoredInstance> {
        let row = self
            .db
            .query_row(
                "SELECT name, kind, config, log_level FROM instances WHERE name=?1",
                [name],
                row_to_stored_instance,
            )
            .map_err(|error| missing_row(error, "instance not found"))?;
        row
    }
    pub fn add_instance(&self, instance: StoredInstance) -> Result<()> {
        if instance.kind == CoreKind::Server {
            anyhow::ensure!(
                !instance.name.is_empty(),
                crate::error::message(ErrorCode::InvalidRequest, "instance name cannot be empty")
            );
        } else {
            validate_instance_name(&instance.name)?;
        }
        let tx = ImmediateTx::begin(&self.db)?;
        let exists: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM instances WHERE name = ?1 COLLATE NOCASE)",
            [&instance.name],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            !exists,
            crate::error::message(ErrorCode::Conflict, "instance name already exists")
        );
        if instance.kind != CoreKind::Server {
            let count: usize = self.db.query_row(
                "SELECT COUNT(*) FROM instances WHERE kind != 'server'",
                [],
                |row| row.get(0),
            )?;
            anyhow::ensure!(
                count < MAX_NON_SERVER_INSTANCES,
                crate::error::message(ErrorCode::InvalidRequest, "Maximum 64 instances")
            );
        }
        let position: i64 = self.db.query_row(
            "SELECT COALESCE(MAX(position) + 1, 0) FROM instances",
            [],
            |row| row.get(0),
        )?;
        self.db.execute(
            "INSERT INTO instances(name, kind, config, log_level, position) VALUES(?1, ?2, ?3, ?4, ?5)",
            params![
                instance.name,
                kind_str(instance.kind),
                instance.config.to_string_lossy(),
                instance.log_level.as_str(),
                position
            ],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn remove_instance(&self, name: &str) -> Result<()> {
        let tx = ImmediateTx::begin(&self.db)?;
        let changed = self
            .db
            .execute("DELETE FROM instances WHERE name=?1", [name])?;
        anyhow::ensure!(
            changed == 1,
            crate::error::message(ErrorCode::NotFound, "instance not found")
        );
        self.db
            .execute("DELETE FROM identities WHERE name=?1", [name])?;
        tx.commit()?;
        Ok(())
    }
    pub fn set_instance_config(&self, name: &str, config: PathBuf) -> Result<()> {
        let changed = self.db.execute(
            "UPDATE instances SET config=?2 WHERE name=?1",
            params![name, config.to_string_lossy()],
        )?;
        anyhow::ensure!(
            changed == 1,
            crate::error::message(ErrorCode::NotFound, "instance not found")
        );
        Ok(())
    }
    pub fn set_instance_log_level(&self, name: &str, level: LogLevel) -> Result<()> {
        let changed = self.db.execute(
            "UPDATE instances SET log_level=?2 WHERE name=?1",
            params![name, level.as_str()],
        )?;
        anyhow::ensure!(
            changed == 1,
            crate::error::message(ErrorCode::NotFound, "instance not found")
        );
        Ok(())
    }
    pub fn start_bindings(&self) -> Result<BTreeMap<String, Vec<String>>> {
        let mut query = self.db.prepare(
            "SELECT instance_name, target_name FROM instance_start_bindings ORDER BY instance_name ASC, position ASC, target_name ASC",
        )?;
        let rows = query
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut bindings: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (instance_name, target_name) in rows {
            bindings.entry(instance_name).or_default().push(target_name);
        }
        Ok(bindings)
    }
    pub fn set_start_bindings(&self, instance_name: &str, targets: Vec<String>) -> Result<()> {
        let tx = ImmediateTx::begin(&self.db)?;
        let exists: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM instances WHERE name = ?1)",
            [instance_name],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            exists,
            crate::error::message(ErrorCode::NotFound, "instance not found")
        );
        let mut unique = HashSet::new();
        let targets: Vec<String> = targets
            .into_iter()
            .filter(|target| unique.insert(target.clone()))
            .collect();
        for target in &targets {
            anyhow::ensure!(
                target != instance_name,
                crate::error::message(ErrorCode::InvalidRequest, "instance cannot bind to itself")
            );
            let target_exists: bool = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM instances WHERE name = ?1)",
                [target],
                |row| row.get(0),
            )?;
            anyhow::ensure!(
                target_exists,
                crate::error::message(ErrorCode::NotFound, "binding target not found")
            );
        }
        self.db.execute(
            "DELETE FROM instance_start_bindings WHERE instance_name = ?1",
            [instance_name],
        )?;
        for (idx, target) in targets.iter().enumerate() {
            self.db.execute(
                "INSERT INTO instance_start_bindings(instance_name, target_name, position) VALUES(?1, ?2, ?3)",
                params![instance_name, target, idx as i64],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn migrate_legacy_registry(&self, config_dir: PathBuf, state_dir: PathBuf) -> Result<bool> {
        let already_migrated: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM migrations WHERE name = ?1)",
            [LEGACY_MIGRATION_NAME],
            |row| row.get(0),
        )?;
        if already_migrated {
            return Ok(false);
        }

        let primary = config_dir.join("instances.toml");
        let fallback = state_dir.join("instances.toml");
        let registry_path = if primary.exists() {
            Some(primary)
        } else if fallback.exists() {
            Some(fallback)
        } else {
            None
        };
        let runtime_path = state_dir.join("runtime.json");

        if registry_path.is_none() && !runtime_path.exists() {
            let has_non_server: bool = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM instances WHERE kind != 'server')",
                [],
                |row| row.get(0),
            )?;
            if has_non_server {
                self.db.execute(
                    "INSERT OR IGNORE INTO migrations(name, applied_at_ms) VALUES(?1, ?2)",
                    params![LEGACY_MIGRATION_NAME, now()],
                )?;
            }
            return Ok(false);
        }

        let mut registry = if let Some(path) = &registry_path {
            let text = std::fs::read_to_string(path).with_context(|| {
                format!(
                    "Read legacy registry {}; original file is retained",
                    path.display()
                )
            })?;
            toml::from_str::<LegacyRegistry>(&text).with_context(|| {
                format!(
                    "Parse legacy registry {}; original file is retained",
                    path.display()
                )
            })?
        } else {
            LegacyRegistry::default()
        };

        anyhow::ensure!(
            registry.instances.len() <= MAX_NON_SERVER_INSTANCES,
            crate::error::message(ErrorCode::InvalidRequest, "Maximum 64 instances")
        );
        let mut names = HashSet::new();
        for instance in &registry.instances {
            validate_instance_name(&instance.name).with_context(|| {
                format!(
                    "Invalid legacy registry entry {}; original file is retained",
                    registry_path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| instance.name.clone())
                )
            })?;
            anyhow::ensure!(
                instance.kind != CoreKind::Server,
                crate::error::message(
                    ErrorCode::InvalidRequest,
                    "Server entries cannot be loaded from legacy registry; original file is retained"
                )
            );
            anyhow::ensure!(
                names.insert(instance.name.to_ascii_lowercase()),
                crate::error::message(
                    ErrorCode::Conflict,
                    "Duplicate instance name in legacy registry; original file is retained"
                )
            );
        }

        let runtime = if runtime_path.exists() {
            let bytes = std::fs::read(&runtime_path).with_context(|| {
                format!(
                    "Read legacy runtime state {}; original file is retained",
                    runtime_path.display()
                )
            })?;
            serde_json::from_slice::<LegacyRuntimeState>(&bytes).with_context(|| {
                format!(
                    "Parse legacy runtime state {}; original file is retained",
                    runtime_path.display()
                )
            })?
        } else {
            LegacyRuntimeState {
                log_levels: std::mem::take(&mut registry.log_levels),
            }
        };
        let log_levels = runtime.log_levels;

        // Validate against existing SQLite state before opening a write transaction.
        let mut existing_stmt = self.db.prepare("SELECT name FROM instances")?;
        let existing_names: HashSet<String> = existing_stmt
            .query_map([], |row| Ok(row.get::<_, String>(0)?.to_ascii_lowercase()))?
            .collect::<std::result::Result<_, _>>()?;
        drop(existing_stmt);
        for instance in &registry.instances {
            anyhow::ensure!(
                !existing_names.contains(&instance.name.to_ascii_lowercase()),
                crate::error::message(
                    ErrorCode::Conflict,
                    "Legacy instance name collides with existing instance in database"
                )
            );
        }

        let tx = ImmediateTx::begin(&self.db)?;
        let already_migrated_in_tx: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM migrations WHERE name = ?1)",
            [LEGACY_MIGRATION_NAME],
            |row| row.get(0),
        )?;
        if already_migrated_in_tx {
            return Ok(false);
        }

        let base_pos: i64 = self.db.query_row(
            "SELECT COALESCE(MAX(position) + 1, 0) FROM instances",
            [],
            |row| row.get(0),
        )?;
        for (idx, instance) in registry.instances.iter().enumerate() {
            let level = log_levels.get(&instance.name).copied().unwrap_or_default();
            self.db.execute(
                "INSERT INTO instances(name, kind, config, log_level, position) VALUES(?1, ?2, ?3, ?4, ?5)",
                params![
                    instance.name,
                    kind_str(instance.kind),
                    instance.config.to_string_lossy(),
                    level.as_str(),
                    base_pos + idx as i64
                ],
            )?;
            self.db.execute(
                "INSERT OR IGNORE INTO identities(name, id) VALUES(?1, ?2)",
                params![instance.name, uuid::Uuid::new_v4().to_string()],
            )?;
        }

        let mut known_stmt = self.db.prepare("SELECT name FROM instances")?;
        let known_names: HashSet<String> = known_stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<_, _>>()?;
        drop(known_stmt);

        let sorted_bindings: BTreeMap<String, Vec<String>> =
            registry.start_bindings.into_iter().collect();
        for (instance_name, targets) in sorted_bindings {
            if !known_names.contains(&instance_name) {
                continue;
            }
            let mut seen = HashSet::new();
            let mut pos = 0i64;
            for target in targets {
                if !known_names.contains(&target) || !seen.insert(target.clone()) {
                    continue;
                }
                self.db.execute(
                    "INSERT INTO instance_start_bindings(instance_name, target_name, position) VALUES(?1, ?2, ?3)",
                    params![instance_name, target, pos],
                )?;
                pos += 1;
            }
        }

        self.db.execute(
            "INSERT INTO migrations(name, applied_at_ms) VALUES(?1, ?2)",
            params![LEGACY_MIGRATION_NAME, now()],
        )?;
        tx.commit()?;
        Ok(true)
    }
    pub fn remember_agent(&self, agent: Agent) -> Result<()> {
        self.db.execute("INSERT INTO controller_agents(id,body) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET body=excluded.body",params![agent.id,serde_json::to_string(&agent)?])?;
        Ok(())
    }
    pub fn snapshot(&self, id: &str, body: &str) -> Result<()> {
        self.db.execute("INSERT INTO controller_snapshots(id,body) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET body=excluded.body",params![id,body])?;
        Ok(())
    }
    pub fn remembered_agents(&self) -> Result<Vec<Agent>> {
        let mut statement = self
            .db
            .prepare("SELECT body FROM controller_agents ORDER BY id")?;
        let texts = statement
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        texts
            .into_iter()
            .map(|s| Ok(serde_json::from_str(&s)?))
            .collect()
    }
    pub fn route(&self, operation: &str, agent: &str, request: &str, state: &str) -> Result<()> {
        operation_id(operation)?;
        let prior: Option<String> = self
            .db
            .query_row(
                "SELECT agent_id FROM controller_routes WHERE operation_id=?1",
                [operation],
                |row| row.get(0),
            )
            .optional()?;
        anyhow::ensure!(
            prior.as_deref().is_none_or(|owner| owner == agent),
            crate::error::message(
                ErrorCode::Conflict,
                "operation ID already belongs to another agent"
            )
        );
        self.db.execute("INSERT INTO controller_routes(operation_id,agent_id,request_id,state,updated_ms) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(operation_id) DO UPDATE SET request_id=excluded.request_id,state=excluded.state,updated_ms=excluded.updated_ms",params![operation,agent,request,state,now()])?;
        Ok(())
    }
}
pub fn now() -> String {
    astra_ipc::progress::now_ms().to_string()
}
pub fn revision(text: &str) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(text.as_bytes()))
}

#[cfg(test)]
#[path = "test/store_test.rs"]
mod tests;

#[cfg(test)]
#[path = "test/network_store_test.rs"]
mod network_tests;

#[cfg(test)]
#[path = "test/storage_error_test.rs"]
mod error_tests;
