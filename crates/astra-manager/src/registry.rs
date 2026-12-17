//! In-memory operation, event, and network report state with atomic TOML instance persistence.
use anyhow::{Context, Result};
use astra_ipc::management::v2::*;
use astra_model::logging::LogLevel;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::watch;

pub const MAX_INSTANCES: usize = 64;
pub const MAX_OPERATIONS: usize = 256;
pub const MAX_EVENTS: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredInstance {
    pub name: String,
    pub config: PathBuf,
    #[serde(default)]
    pub log_level: LogLevel,
    #[serde(default)]
    pub inbound_takeover: InboundTakeover,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStoredInstance {
    name: String,
    #[serde(default)]
    kind: Option<String>,
    config: PathBuf,
    #[serde(default)]
    log_level: LogLevel,
    #[serde(default)]
    inbound_takeover: InboundTakeover,
}

#[derive(Debug, Clone, Serialize)]
struct InstancesFile<'a> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_profile: &'a Option<String>,
    instances: &'a [StoredInstance],
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawInstancesFile {
    active_profile: Option<String>,
    instances: Vec<RawStoredInstance>,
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

pub fn now() -> u64 {
    astra_ipc::progress::now_ms()
}

pub fn revision(text: &str) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(text.as_bytes()))
}

/// Deterministic UUIDv5-shaped identity derived from the instance name.
pub fn instance_id(name: &str) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"astra-instance-id:");
    hasher.update(name.as_bytes());
    let hash = hasher.finalize();
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        hash[0], hash[1], hash[2], hash[3],
        hash[4], hash[5],
        (hash[6] & 0x0f) | 0x50, hash[7],
        (hash[8] & 0x3f) | 0x80, hash[9],
        hash[10], hash[11], hash[12], hash[13], hash[14], hash[15]
    )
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

fn validate_stored_instance(instance: &StoredInstance) -> Result<()> {
    validate_instance_name(&instance.name)
}

fn operation_id(id: &str) -> Result<()> {
    anyhow::ensure!(
        !id.is_empty() && id.len() <= 160,
        crate::error::message(ErrorCode::InvalidRequest, "invalid operation ID")
    );
    Ok(())
}

fn clamp_event_limit(limit: usize) -> usize {
    limit.clamp(16, MAX_EVENTS)
}

#[derive(Clone)]
struct OperationRecord {
    fingerprint: String,
    task: Task,
    response: Option<ResponseBody>,
}

#[derive(Clone)]
struct EventRecord {
    seq: u64,
    operation_id: Option<String>,
    kind: String,
    message: String,
    payload: Option<EventPayload>,
    timestamp_ms: u64,
    raw_len: usize,
}

impl EventRecord {
    fn to_ipc(&self) -> Event {
        Event {
            sequence: self.seq,
            operation_id: self.operation_id.clone(),
            kind: self.kind.clone(),
            message: self.message.clone(),
            payload: self.payload.clone(),
            timestamp_ms: self.timestamp_ms,
        }
    }

    fn accounting_bytes(&self) -> usize {
        self.raw_len + self.kind.len() + self.operation_id.as_ref().map_or(0, String::len) + 128
    }
}

#[derive(Clone)]
struct StoredNetworkItem {
    sequence: u64,
    body_len: usize,
    item: NetworkResult,
}

#[derive(Clone)]
struct NetworkEntry {
    report: NetworkReport,
    items: Vec<StoredNetworkItem>,
    bytes: usize,
    event_count: usize,
    updated_ms: u64,
}

impl NetworkEntry {
    fn header_bytes(&self) -> usize {
        serde_json::to_string(&self.report).map_or(512, |s| s.len())
    }
}

struct State {
    instances_path: Option<PathBuf>,
    active_profile: Option<String>,
    instances: Vec<StoredInstance>,
    event_limit: usize,
    operations: HashMap<String, OperationRecord>,
    op_order: VecDeque<String>,
    next_event_seq: u64,
    retention_floor: u64,
    events: VecDeque<EventRecord>,
    event_tx: watch::Sender<u64>,
    network_reports: HashMap<String, NetworkEntry>,
}

#[cfg(test)]
#[derive(Default)]
struct TestFaults {
    fail_reads: Option<String>,
    fail_finish: Option<(String, String)>,
    fail_network_state: Option<(String, NetworkState, String)>,
    fail_network_prune: Option<String>,
}

/// Thread-safe in-memory state store backed by `<state_dir>/instances.toml`.
#[derive(Clone)]
pub struct Registry {
    inner: Arc<Mutex<State>>,
    event_tx: watch::Sender<u64>,
    #[cfg(test)]
    faults: Arc<Mutex<TestFaults>>,
}

impl Registry {
    /// Open or initialize the registry in `state_dir`, reading `instances.toml` if present.
    pub fn open(state_dir: &Path, event_buffer: usize) -> Result<Self> {
        crate::private_dir(state_dir)
            .with_context(|| format!("Prepare registry directory {}", state_dir.display()))?;
        let path = state_dir.join("instances.toml");
        let (active_profile, instances) = load_instances_file(&path)?;
        let (event_tx, _) = watch::channel(0u64);
        Ok(Self {
            inner: Arc::new(Mutex::new(State {
                instances_path: Some(path),
                active_profile,
                instances,
                event_limit: clamp_event_limit(event_buffer),
                operations: HashMap::new(),
                op_order: VecDeque::new(),
                next_event_seq: 0,
                retention_floor: 0,
                events: VecDeque::new(),
                event_tx: event_tx.clone(),
                network_reports: HashMap::new(),
            })),
            event_tx,
            #[cfg(test)]
            faults: Default::default(),
        })
    }

    #[cfg(test)]
    pub fn in_memory(event_buffer: usize) -> Self {
        let (event_tx, _) = watch::channel(0u64);
        Self {
            inner: Arc::new(Mutex::new(State {
                instances_path: None,
                active_profile: None,
                instances: Vec::new(),
                event_limit: clamp_event_limit(event_buffer),
                operations: HashMap::new(),
                op_order: VecDeque::new(),
                next_event_seq: 0,
                retention_floor: 0,
                events: VecDeque::new(),
                event_tx: event_tx.clone(),
                network_reports: HashMap::new(),
            })),
            event_tx,
            faults: Default::default(),
        }
    }

    pub fn subscribe_events(&self) -> watch::Receiver<u64> {
        self.event_tx.subscribe()
    }

    pub fn set_event_limit(&self, limit: usize) {
        let mut state = self.lock();
        state.event_limit = clamp_event_limit(limit);
        trim_events_locked(&mut state);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    fn check_read_fault(&self) -> Result<()> {
        if let Some(message) = self.faults.lock().unwrap().fail_reads.clone() {
            return Err(crate::error::message(ErrorCode::Internal, message));
        }
        Ok(())
    }

    #[cfg(not(test))]
    fn check_read_fault(&self) -> Result<()> {
        Ok(())
    }

    #[cfg(test)]
    fn check_finish_fault(&self, id: &str) -> Result<()> {
        if let Some((target, message)) = self.faults.lock().unwrap().fail_finish.clone() {
            if target == id {
                return Err(crate::error::message(ErrorCode::Internal, message));
            }
        }
        Ok(())
    }

    #[cfg(not(test))]
    fn check_finish_fault(&self, _id: &str) -> Result<()> {
        Ok(())
    }

    #[cfg(test)]
    fn check_network_state_fault(&self, id: &str, next_state: NetworkState) -> Result<()> {
        if let Some((target_id, target_state, message)) =
            self.faults.lock().unwrap().fail_network_state.clone()
        {
            if target_id == id && target_state == next_state {
                return Err(crate::error::message(ErrorCode::Internal, message));
            }
        }
        Ok(())
    }

    #[cfg(not(test))]
    fn check_network_state_fault(&self, _id: &str, _next_state: NetworkState) -> Result<()> {
        Ok(())
    }

    #[cfg(test)]
    fn check_network_prune_fault(&self) -> Result<()> {
        if let Some(message) = self.faults.lock().unwrap().fail_network_prune.clone() {
            return Err(crate::error::message(ErrorCode::Internal, message));
        }
        Ok(())
    }

    #[cfg(not(test))]
    fn check_network_prune_fault(&self) -> Result<()> {
        Ok(())
    }

    // --- Instance Registry ---

    pub fn instances(&self) -> Result<Vec<StoredInstance>> {
        self.check_read_fault()?;
        Ok(self.lock().instances.clone())
    }

    pub fn instance(&self, name: &str) -> Result<StoredInstance> {
        self.check_read_fault()?;
        self.lock()
            .instances
            .iter()
            .find(|i| i.name == name)
            .cloned()
            .ok_or_else(|| crate::error::message(ErrorCode::NotFound, "instance not found"))
    }

    pub fn active_profile(&self) -> Result<Option<String>> {
        self.check_read_fault()?;
        Ok(self.lock().active_profile.clone())
    }

    pub fn set_active_profile(&self, name: Option<&str>) -> Result<()> {
        let mut state = self.lock();
        if let Some(target) = name {
            anyhow::ensure!(
                state.instances.iter().any(|i| i.name == target),
                crate::error::message(ErrorCode::NotFound, "instance not found")
            );
        }
        let next = name.map(str::to_owned);
        if state.active_profile == next {
            return Ok(());
        }
        persist_instances(state.instances_path.as_deref(), &next, &state.instances)?;
        state.active_profile = next;
        Ok(())
    }

    pub fn add_instance(&self, instance: StoredInstance) -> Result<()> {
        validate_stored_instance(&instance)?;
        let mut state = self.lock();
        anyhow::ensure!(
            !state
                .instances
                .iter()
                .any(|existing| existing.name.eq_ignore_ascii_case(&instance.name)),
            crate::error::message(ErrorCode::Conflict, "instance name already exists")
        );
        anyhow::ensure!(
            state.instances.len() < MAX_INSTANCES,
            crate::error::message(ErrorCode::InvalidRequest, "Maximum 64 instances")
        );
        let mut updated = state.instances.clone();
        updated.push(instance);
        persist_instances(
            state.instances_path.as_deref(),
            &state.active_profile,
            &updated,
        )?;
        state.instances = updated;
        Ok(())
    }

    pub fn remove_instance(&self, name: &str) -> Result<()> {
        let mut state = self.lock();
        let Some(pos) = state.instances.iter().position(|i| i.name == name) else {
            anyhow::bail!(crate::error::message(
                ErrorCode::NotFound,
                "instance not found"
            ));
        };
        let mut updated = state.instances.clone();
        updated.remove(pos);
        let next_active = if state.active_profile.as_deref() == Some(name) {
            None
        } else {
            state.active_profile.clone()
        };
        persist_instances(state.instances_path.as_deref(), &next_active, &updated)?;
        state.instances = updated;
        state.active_profile = next_active;
        Ok(())
    }

    pub fn set_instance_config(&self, name: &str, config: PathBuf) -> Result<()> {
        let mut state = self.lock();
        let Some(pos) = state.instances.iter().position(|i| i.name == name) else {
            anyhow::bail!(crate::error::message(
                ErrorCode::NotFound,
                "instance not found"
            ));
        };
        let mut updated = state.instances.clone();
        updated[pos].config = config;
        persist_instances(
            state.instances_path.as_deref(),
            &state.active_profile,
            &updated,
        )?;
        state.instances = updated;
        Ok(())
    }

    pub fn set_instance_log_level(&self, name: &str, level: LogLevel) -> Result<()> {
        let mut state = self.lock();
        let Some(pos) = state.instances.iter().position(|i| i.name == name) else {
            anyhow::bail!(crate::error::message(
                ErrorCode::NotFound,
                "instance not found"
            ));
        };
        let mut updated = state.instances.clone();
        updated[pos].log_level = level;
        persist_instances(
            state.instances_path.as_deref(),
            &state.active_profile,
            &updated,
        )?;
        state.instances = updated;
        Ok(())
    }

    pub fn set_instance_inbound_takeover(
        &self,
        name: &str,
        inbound_takeover: InboundTakeover,
    ) -> Result<()> {
        let mut state = self.lock();
        let Some(pos) = state.instances.iter().position(|i| i.name == name) else {
            anyhow::bail!(crate::error::message(
                ErrorCode::NotFound,
                "instance not found"
            ));
        };
        if state.instances[pos].inbound_takeover == inbound_takeover {
            return Ok(());
        }
        let mut updated = state.instances.clone();
        updated[pos].inbound_takeover = inbound_takeover;
        persist_instances(
            state.instances_path.as_deref(),
            &state.active_profile,
            &updated,
        )?;
        state.instances = updated;
        Ok(())
    }

    pub fn set_instance_takeover_and_active_profile(
        &self,
        name: &str,
        inbound_takeover: Option<InboundTakeover>,
        active_profile: Option<&str>,
    ) -> Result<()> {
        let mut state = self.lock();
        let Some(pos) = state.instances.iter().position(|i| i.name == name) else {
            anyhow::bail!(crate::error::message(
                ErrorCode::NotFound,
                "instance not found"
            ));
        };
        if let Some(target) = active_profile {
            anyhow::ensure!(
                state.instances.iter().any(|i| i.name == target),
                crate::error::message(ErrorCode::NotFound, "instance not found")
            );
        }
        let next_active = active_profile.map(str::to_owned);
        let takeover_changed =
            inbound_takeover.is_some_and(|t| state.instances[pos].inbound_takeover != t);
        let active_changed = state.active_profile != next_active;
        if !takeover_changed && !active_changed {
            return Ok(());
        }
        let mut updated = state.instances.clone();
        if let Some(t) = inbound_takeover {
            updated[pos].inbound_takeover = t;
        }
        persist_instances(state.instances_path.as_deref(), &next_active, &updated)?;
        state.instances = updated;
        state.active_profile = next_active;
        Ok(())
    }

    pub fn identity(&self, name: &str) -> Result<String> {
        self.check_read_fault()?;
        Ok(instance_id(name))
    }

    pub fn resolve(&self, reference: &str) -> Result<String> {
        self.check_read_fault()?;
        let state = self.lock();
        Ok(state
            .instances
            .iter()
            .find(|inst| inst.name == reference || instance_id(&inst.name) == reference)
            .map(|inst| inst.name.clone())
            .unwrap_or_else(|| reference.to_owned()))
    }

    // --- Operations & Events ---

    pub fn begin(&self, id: &str, fingerprint: &str) -> Result<Option<ResponseBody>> {
        operation_id(id)?;
        let mut state = self.lock();
        if let Some(existing) = state.operations.get(id) {
            anyhow::ensure!(
                existing.fingerprint == fingerprint,
                crate::error::message(
                    ErrorCode::Conflict,
                    "operation ID already identifies different input"
                )
            );
            return Ok(Some(
                existing
                    .response
                    .clone()
                    .unwrap_or_else(|| ResponseBody::Task(existing.task.clone())),
            ));
        }
        evict_operation_if_full(&mut state);
        let task = Task {
            id: id.into(),
            state: TaskState::Running,
            message: "Executing".into(),
            started_ms: now(),
            finished_ms: None,
        };
        state.operations.insert(
            id.to_owned(),
            OperationRecord {
                fingerprint: fingerprint.to_owned(),
                task,
                response: None,
            },
        );
        state.op_order.push_back(id.to_owned());
        push_event_locked(
            &mut state,
            Some(id),
            "operation_started",
            "Operation started",
        )?;
        Ok(None)
    }

    pub fn finish(
        &self,
        id: &str,
        result: Option<&ResponseBody>,
        outcome: FinishOutcome,
    ) -> Result<()> {
        self.check_finish_fault(id)?;
        let mut state = self.lock();
        let Some(mut record) = state.operations.get(id).cloned() else {
            anyhow::bail!(crate::error::message(
                ErrorCode::NotFound,
                "operation not found"
            ));
        };
        let error = match outcome {
            FinishOutcome::Complete => {
                record.task.state = TaskState::Complete;
                None
            }
            FinishOutcome::Failed(message) => {
                record.task.state = TaskState::Failed;
                Some(message)
            }
            FinishOutcome::OutcomeUnknown(message) => {
                record.task.state = TaskState::OutcomeUnknown;
                Some(message)
            }
        };
        record.task.message = error.clone().unwrap_or_else(|| match result {
            Some(ResponseBody::SaveOutcome(save)) => save.message.clone(),
            Some(ResponseBody::StartOutcome(StartOutcome::Started { message }))
            | Some(ResponseBody::StartOutcome(StartOutcome::StaleSession { message })) => {
                message.clone()
            }
            Some(ResponseBody::StartOutcome(StartOutcome::ConfigRegenerated(_))) => {
                "Default configuration created".into()
            }
            _ => "Completed".into(),
        });
        record.task.finished_ms = Some(now());
        // Failed operations also record a terminal result, so identical IDs never execute again.
        let response = result
            .cloned()
            .unwrap_or_else(|| ResponseBody::Task(record.task.clone()));
        record.response = Some(response);
        let event_kind = if error.is_some()
            || matches!(
                record.task.state,
                TaskState::Failed | TaskState::NeedsRecovery | TaskState::OutcomeUnknown
            ) {
            "operation_failed"
        } else {
            "operation_complete"
        };
        let event_message = record.task.message.clone();
        state.operations.insert(id.to_owned(), record);
        push_event_locked(&mut state, Some(id), event_kind, &event_message)?;
        Ok(())
    }

    pub fn task(&self, id: &str) -> Result<Task> {
        self.check_read_fault()?;
        self.lock()
            .operations
            .get(id)
            .map(|r| r.task.clone())
            .ok_or_else(|| crate::error::message(ErrorCode::NotFound, "operation not found"))
    }

    pub fn tasks(&self, limit: u16) -> Result<Vec<Task>> {
        self.check_read_fault()?;
        let state = self.lock();
        let limit = usize::from(limit.clamp(1, 256));
        Ok(state
            .op_order
            .iter()
            .rev()
            .filter_map(|id| state.operations.get(id).map(|r| r.task.clone()))
            .take(limit)
            .collect())
    }

    pub fn event(&self, id: Option<&str>, kind: &str, message: &str) -> Result<()> {
        let mut state = self.lock();
        push_event_locked(&mut state, id, kind, message)
    }

    pub fn emit_event(
        &self,
        id: Option<&str>,
        kind: &str,
        message: &str,
        payload: Option<EventPayload>,
    ) -> Result<()> {
        let mut state = self.lock();
        push_event_with_payload_locked(&mut state, id, kind, message, payload)
    }

    pub fn events(&self, after: u64, limit: u16) -> Result<EventBatch> {
        self.check_read_fault()?;
        let limit = usize::from(limit.clamp(1, 256));
        let state = self.lock();
        let first = state.events.front().map_or(0, |event| event.seq);
        let events: Vec<Event> = state
            .events
            .iter()
            .filter(|event| event.seq > after)
            .take(limit)
            .map(EventRecord::to_ipc)
            .collect();
        let resync_required =
            after > 0 && (first > after.saturating_add(1) || after < state.retention_floor);
        let cursor = events
            .last()
            .map_or(if resync_required { state.next_event_seq.max(after) } else { after }, |e| e.sequence);
        Ok(EventBatch {
            events,
            cursor,
            resync_required,
        })
    }

    // --- Network Diagnostic Reports ---

    pub fn network_terminal(&self, id: &str) -> Result<bool> {
        self.check_read_fault()?;
        Ok(self
            .lock()
            .network_reports
            .get(id)
            .is_some_and(|entry| entry.report.state.terminal()))
    }

    pub fn network_existing(&self, id: &str, fingerprint: &str) -> Result<Option<Task>> {
        operation_id(id)?;
        self.check_read_fault()?;
        let state = self.lock();
        state
            .operations
            .get(id)
            .map(|record| {
                anyhow::ensure!(
                    record.fingerprint == fingerprint,
                    crate::error::message(
                        ErrorCode::Conflict,
                        "operation ID already identifies different input"
                    )
                );
                Ok(record.task.clone())
            })
            .transpose()
    }

    pub fn begin_network(&self, id: &str, fingerprint: &str) -> Result<Task> {
        operation_id(id)?;
        self.check_network_prune_fault()?;
        let mut state = self.lock();
        anyhow::ensure!(
            !state.operations.contains_key(id),
            crate::error::message(ErrorCode::Conflict, "operation ID already exists")
        );
        evict_operation_if_full(&mut state);
        let started_ms = now();
        let task = Task {
            id: id.into(),
            state: TaskState::Running,
            message: "Diagnostic queued".into(),
            started_ms,
            finished_ms: None,
        };
        let report = NetworkReport {
            operation_id: id.into(),
            schema_version: 1,
            revision: 0,
            state: NetworkState::Queued,
            message: task.message.clone(),
            started_ms,
            finished_ms: None,
            truncated: false,
            expired: false,
            items: vec![],
            cursor: 0,
            has_more: false,
        };
        state.operations.insert(
            id.to_owned(),
            OperationRecord {
                fingerprint: fingerprint.to_owned(),
                task: task.clone(),
                response: None,
            },
        );
        state.op_order.push_back(id.to_owned());
        state.network_reports.insert(
            id.to_owned(),
            NetworkEntry {
                report: report.clone(),
                items: Vec::new(),
                bytes: 0,
                event_count: 0,
                updated_ms: astra_ipc::progress::now_ms(),
            },
        );
        network_event_locked(&mut state, id, None)?;
        prune_network_locked(&mut state)?;
        Ok(task)
    }

    pub fn append_network(&self, id: &str, data: serde_json::Value) -> Result<()> {
        let mut state = self.lock();
        let (truncated, terminal, sequence) = {
            let entry = state.network_reports.get(id).ok_or_else(|| {
                crate::error::message(ErrorCode::NotFound, "network report not found")
            })?;
            (
                entry.report.truncated,
                entry.report.state.terminal(),
                entry.report.cursor + 1,
            )
        };
        anyhow::ensure!(
            !terminal,
            crate::error::message(ErrorCode::Conflict, "Diagnostic already finished")
        );
        if truncated {
            return Ok(());
        }
        let item = NetworkResult {
            id: sequence.to_string(),
            sampled_at_ms: now(),
            data,
        };
        let body_len = serde_json::to_string(&item)?.len();
        let result_id = {
            let entry = state.network_reports.get_mut(id).unwrap();
            // Keep room for metadata and a response envelope, and never split a result item.
            if body_len + 1 > NETWORK_PAGE_BYTES - 4096
                || entry.bytes + body_len > NETWORK_REPORT_BYTES - 4096
            {
                entry.report.truncated = true;
                None
            } else {
                entry.items.push(StoredNetworkItem {
                    sequence,
                    body_len,
                    item,
                });
                entry.bytes += body_len;
                entry.report.cursor = sequence;
                Some(sequence.to_string())
            }
        };
        {
            let entry = state.network_reports.get_mut(id).unwrap();
            entry.report.revision += 1;
            entry.updated_ms = astra_ipc::progress::now_ms();
        }
        network_event_locked(&mut state, id, result_id.as_deref())?;
        prune_network_locked(&mut state)?;
        Ok(())
    }

    pub fn network_truncated(&self, id: &str) -> Result<()> {
        let mut state = self.lock();
        let entry = state.network_reports.get_mut(id).ok_or_else(|| {
            crate::error::message(ErrorCode::NotFound, "network report not found")
        })?;
        entry.report.truncated = true;
        entry.report.revision += 1;
        entry.updated_ms = astra_ipc::progress::now_ms();
        Ok(())
    }

    pub fn network_state(&self, id: &str, next_state: NetworkState, message: &str) -> Result<()> {
        self.check_network_state_fault(id, next_state)?;
        let mut state = self.lock();
        let (final_state, report_message, finished_ms) = {
            let entry = state.network_reports.get_mut(id).ok_or_else(|| {
                crate::error::message(ErrorCode::NotFound, "network report not found")
            })?;
            anyhow::ensure!(
                !entry.report.state.terminal(),
                crate::error::message(ErrorCode::Conflict, "Diagnostic already finished")
            );
            entry.report.state = if next_state == NetworkState::Complete && entry.report.truncated {
                NetworkState::Partial
            } else {
                next_state
            };
            entry.report.message = message.chars().take(512).collect();
            if entry.report.truncated {
                entry.report.message.push_str("; evidence truncated");
            }
            entry.report.revision += 1;
            if next_state.terminal() {
                entry.report.finished_ms = Some(now());
            }
            entry.updated_ms = astra_ipc::progress::now_ms();
            (
                entry.report.state,
                entry.report.message.clone(),
                entry.report.finished_ms,
            )
        };
        if let Some(record) = state.operations.get_mut(id) {
            record.task.state = match final_state {
                NetworkState::Queued | NetworkState::Running => TaskState::Running,
                NetworkState::Complete => TaskState::Complete,
                NetworkState::Interrupted => TaskState::OutcomeUnknown,
                _ => TaskState::Failed,
            };
            record.task.message = report_message;
            record.task.finished_ms = finished_ms;
            if next_state.terminal() {
                record.response = Some(ResponseBody::Task(record.task.clone()));
            }
        }
        network_event_locked(&mut state, id, None)?;
        prune_network_locked(&mut state)?;
        Ok(())
    }

    pub fn network_report(&self, id: &str, cursor: Option<u64>) -> Result<NetworkReport> {
        self.check_read_fault()?;
        self.check_network_prune_fault()?;
        let mut state = self.lock();
        prune_network_locked(&mut state)?;
        let entry = state.network_reports.get(id).ok_or_else(|| {
            crate::error::message(ErrorCode::NotFound, "network report not found")
        })?;
        let cursor = cursor.unwrap_or(0);
        let report_last = entry.report.cursor;
        anyhow::ensure!(
            cursor <= report_last,
            crate::error::message(
                ErrorCode::InvalidRequest,
                "network report cursor is ahead of the report"
            )
        );
        let mut report = entry.report.clone();
        if report.expired {
            return Ok(report);
        }
        let last = report.cursor;
        report.cursor = cursor;
        let mut used = 4096;
        for stored in &entry.items {
            if stored.sequence <= cursor {
                continue;
            }
            if used + stored.body_len + 1 > NETWORK_PAGE_BYTES {
                break;
            }
            used += stored.body_len + 1;
            report.cursor = stored.sequence;
            report.items.push(stored.item.clone());
        }
        report.has_more = report.cursor != last;
        Ok(report)
    }

    pub fn prune_network(&self) -> Result<()> {
        self.check_network_prune_fault()?;
        let mut state = self.lock();
        prune_network_locked(&mut state)
    }

    // --- Test Helpers ---

    #[cfg(test)]
    pub(crate) fn operation_response(&self, id: &str) -> Option<ResponseBody> {
        self.lock()
            .operations
            .get(id)
            .and_then(|r| r.response.clone())
    }

    #[cfg(test)]
    pub(crate) fn network_event_count_for_test(&self, id: &str) -> Option<usize> {
        self.lock().network_reports.get(id).map(|e| e.event_count)
    }

    #[cfg(test)]
    pub(crate) fn retained_network_count_for_test(&self) -> usize {
        self.lock()
            .network_reports
            .values()
            .filter(|e| !e.report.expired)
            .count()
    }

    #[cfg(test)]
    pub(crate) fn network_report_bytes_for_test(&self, id: &str) -> Option<usize> {
        self.lock()
            .network_reports
            .get(id)
            .map(|e| e.bytes + e.header_bytes())
    }

    #[cfg(test)]
    pub(crate) fn set_network_updated_for_test(&self, id: &str, updated_ms: u64) {
        if let Some(entry) = self.lock().network_reports.get_mut(id) {
            entry.updated_ms = updated_ms;
        }
    }

    #[cfg(test)]
    pub(crate) fn set_network_bytes_for_test(&self, id: &str, bytes: usize) {
        if let Some(entry) = self.lock().network_reports.get_mut(id) {
            entry.bytes = bytes;
        }
    }

    #[cfg(test)]
    pub(crate) fn network_entry_for_test(&self, id: &str) -> Option<(bool, usize)> {
        self.lock()
            .network_reports
            .get(id)
            .map(|e| (e.report.expired, e.items.len()))
    }

    #[cfg(test)]
    pub(crate) fn fail_reads_for_test(&self, message: Option<&str>) {
        self.faults.lock().unwrap().fail_reads = message.map(str::to_owned);
    }

    #[cfg(test)]
    pub(crate) fn fail_finish_for_test(&self, id: Option<&str>, message: &str) {
        self.faults.lock().unwrap().fail_finish =
            id.map(|value| (value.to_owned(), message.to_owned()));
    }

    #[cfg(test)]
    pub(crate) fn fail_network_state_for_test(
        &self,
        target: Option<(&str, NetworkState)>,
        message: &str,
    ) {
        self.faults.lock().unwrap().fail_network_state =
            target.map(|(id, state)| (id.to_owned(), state, message.to_owned()));
    }

    #[cfg(test)]
    pub(crate) fn fail_network_prune_for_test(&self, message: Option<&str>) {
        self.faults.lock().unwrap().fail_network_prune = message.map(str::to_owned);
    }
}

fn load_instances_file(path: &Path) -> Result<(Option<String>, Vec<StoredInstance>)> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((None, Vec::new()))
        }
        Err(error) => {
            return Err(error).with_context(|| format!("Read instance registry {}", path.display()))
        }
    };
    anyhow::ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "Instance registry must be a regular file; retained unchanged: {}",
        path.display()
    );
    let bytes = astra_platform::storage::read_bounded(path, 4 * 1024 * 1024)
        .with_context(|| format!("Read instance registry {}", path.display()))?;
    let text = std::str::from_utf8(&bytes)
        .with_context(|| format!("Invalid UTF-8 in instance registry {}", path.display()))?;
    let parsed: RawInstancesFile = toml::from_str(text).with_context(|| {
        format!(
            "Corrupt instance registry; repair or restore a verified backup before starting: {}",
            path.display()
        )
    })?;
    let mut seen = HashSet::new();
    let mut instances = Vec::new();
    for raw in parsed.instances {
        match raw.kind.as_deref() {
            Some(kind) if kind.eq_ignore_ascii_case("server") => {
                eprintln!(
                    "Skipping legacy server instance {:?} in {}",
                    raw.name,
                    path.display()
                );
                continue;
            }
            None => {}
            Some(kind) if kind.eq_ignore_ascii_case("core") => {}
            Some(other) => {
                anyhow::bail!(
                    "Unsupported instance kind {:?} for {:?} in {}; retained unchanged",
                    other,
                    raw.name,
                    path.display()
                );
            }
        }
        let instance = StoredInstance {
            name: raw.name,
            config: raw.config,
            log_level: raw.log_level,
            inbound_takeover: raw.inbound_takeover,
        };
        validate_stored_instance(&instance).with_context(|| {
            format!(
                "Invalid instance entry {:?} in {}; retained unchanged",
                instance.name,
                path.display()
            )
        })?;
        let key = instance.name.to_ascii_lowercase();
        anyhow::ensure!(
            seen.insert(key),
            "Duplicate instance {:?} in {}; retained unchanged",
            instance.name,
            path.display()
        );
        instances.push(instance);
    }
    anyhow::ensure!(
        instances.len() <= MAX_INSTANCES,
        "Instance registry exceeds maximum {MAX_INSTANCES} core instances: {}",
        path.display()
    );
    let active_profile = parsed
        .active_profile
        .filter(|name| instances.iter().any(|i| i.name == *name));
    Ok((active_profile, instances))
}

fn persist_instances(
    path: Option<&Path>,
    active_profile: &Option<String>,
    instances: &[StoredInstance],
) -> Result<()> {
    let Some(path) = path else {
        return Ok(());
    };
    let file = InstancesFile {
        active_profile,
        instances,
    };
    let encoded = toml::to_string_pretty(&file)?;
    astra_platform::storage::atomic_write_default(path, encoded.as_bytes())
        .with_context(|| format!("Persist instance registry {}", path.display()))?;
    Ok(())
}

fn evict_operation_if_full(state: &mut State) {
    while state.operations.len() >= MAX_OPERATIONS {
        // Prefer evicting the oldest completed/terminal operation so active
        // operations keep their identity and status tracking.
        let index = state
            .op_order
            .iter()
            .position(|id| {
                state.operations.get(id).is_none_or(|op| {
                    op.response.is_some() && !matches!(op.task.state, TaskState::Running)
                })
            })
            .unwrap_or(0);
        if let Some(evicted_id) = state.op_order.remove(index) {
            state.operations.remove(&evicted_id);
            if state
                .network_reports
                .get(&evicted_id)
                .is_some_and(|e| e.report.state.terminal())
            {
                state.network_reports.remove(&evicted_id);
            }
        } else {
            break;
        }
    }
}

fn trim_events_locked(state: &mut State) {
    while state.events.len() > state.event_limit {
        if let Some(evicted) = state.events.pop_front() {
            state.retention_floor = state.retention_floor.max(evicted.seq);
        }
    }
}

fn push_event_locked(state: &mut State, id: Option<&str>, kind: &str, message: &str) -> Result<()> {
    let (display_message, payload) = if kind == "diagnostics_event" {
        let parsed: serde_json::Value = serde_json::from_str(message)?;
        (
            "Diagnostic progress".to_owned(),
            Some(EventPayload::Diagnostics(parsed)),
        )
    } else {
        (message.to_owned(), None)
    };
    push_event_with_payload_locked(state, id, kind, &display_message, payload)
}

fn push_event_with_payload_locked(
    state: &mut State,
    id: Option<&str>,
    kind: &str,
    message: &str,
    payload: Option<EventPayload>,
) -> Result<()> {
    state.next_event_seq += 1;
    let seq = state.next_event_seq;
    state.events.push_back(EventRecord {
        seq,
        operation_id: id.map(str::to_owned),
        kind: kind.to_owned(),
        message: message.to_owned(),
        payload,
        timestamp_ms: now(),
        raw_len: message.len(),
    });
    trim_events_locked(state);
    let _ = state.event_tx.send_replace(seq);
    Ok(())
}

fn network_event_locked(state: &mut State, id: &str, item: Option<&str>) -> Result<()> {
    let Some((count, report_state, revision)) = state.network_reports.get(id).map(|entry| {
        (
            entry.event_count,
            entry.report.state,
            entry.report.revision,
        )
    }) else {
        anyhow::bail!(crate::error::message(
            ErrorCode::NotFound,
            "network report not found"
        ));
    };
    // Reserve the final slot for the terminal outcome. No response content in events.
    if count >= NETWORK_EVENT_COUNT - usize::from(!report_state.terminal()) {
        return Ok(());
    }
    let message = serde_json::to_string(&serde_json::json!({
        "stage": report_state, "report_revision": revision, "result_id": item
    }))?;
    let event = Event {
        sequence: u64::MAX,
        operation_id: Some(id.to_owned()),
        kind: "network_progress".into(),
        message: message.clone(),
        payload: None,
        timestamp_ms: now(),
    };
    anyhow::ensure!(
        serde_json::to_vec(&event)?.len() <= NETWORK_EVENT_BYTES,
        "Diagnostic event exceeds budget"
    );
    push_event_locked(state, Some(id), "network_progress", &message)?;
    if let Some(entry) = state.network_reports.get_mut(id) {
        entry.event_count += 1;
    }
    Ok(())
}

fn prune_network_locked(state: &mut State) -> Result<()> {
    let cutoff = astra_ipc::progress::now_ms().saturating_sub(NETWORK_RETENTION_MS);
    let mut count = 0usize;
    let mut bytes = 0usize;
    let mut candidates: Vec<(u64, String, usize)> = Vec::new();
    for (id, entry) in &state.network_reports {
        if !entry.report.expired {
            count += 1;
            let size = entry.bytes + entry.header_bytes();
            bytes += size;
            if entry.report.state.terminal() {
                candidates.push((entry.updated_ms, id.clone(), size));
            }
        }
    }
    candidates.sort();
    let event_bytes: usize = state
        .events
        .iter()
        .filter(|event| {
            event
                .operation_id
                .as_deref()
                .is_some_and(|op_id| state.network_reports.contains_key(op_id))
        })
        .map(EventRecord::accounting_bytes)
        .sum();
    bytes += event_bytes;

    for (updated, id, size) in candidates {
        if updated >= cutoff && count <= NETWORK_RETENTION_COUNT && bytes <= NETWORK_RETENTION_BYTES
        {
            continue;
        }
        if let Some(entry) = state.network_reports.get_mut(&id) {
            entry.report.expired = true;
            entry.report.revision += 1;
            entry.items.clear();
            entry.bytes = 0;
        }
        let mut removed_bytes = 0usize;
        let mut max_removed_seq = 0u64;
        state.events.retain(|event| {
            if event.operation_id.as_deref() == Some(id.as_str()) {
                removed_bytes += event.accounting_bytes();
                max_removed_seq = max_removed_seq.max(event.seq);
                false
            } else {
                true
            }
        });
        state.retention_floor = state.retention_floor.max(max_removed_seq);
        count = count.saturating_sub(1);
        bytes = bytes.saturating_sub(size + removed_bytes);
    }
    Ok(())
}

#[cfg(test)]
#[path = "test/registry_test.rs"]
mod tests;
