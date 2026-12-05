//! Async Tokio backend actor driving manager v2 IPC, core control sockets, diagnostics, and log tailing.
use crate::client::{core_link, logs::LogCursor, network_diagnostics, protocol};
use crate::v2::action::{
    BackendEvent, DocKind, ExitProbeResult, LoadedDoc, LogSessionEntry, SystemInfoSnapshot,
    UiCommand,
};
use astra_ipc::management::v2::{self, NetworkReport, NetworkState, ResponseBody, StartOutcome};
use astra_model::{runtime::Command as RuntimeCmd, CoreKind};
use astra_platform::{log_sessions, platform, tui_log};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
};

const REFRESH_INTERVAL: Duration = Duration::from_millis(500);
const DIAG_POLL_INTERVAL: Duration = Duration::from_millis(350);
const MAX_DIAG_POLL_RETRIES: u32 = 6;
const INT_CHANNEL_CAP: usize = 256;
const LOG_INITIAL_WINDOW: u64 = 256 * 1024;
const LOG_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Default)]
struct TaskSlot(Option<JoinHandle<()>>);

impl TaskSlot {
    fn replace(&mut self, handle: JoinHandle<()>) {
        if let Some(prev) = self.0.replace(handle) {
            prev.abort();
        }
    }

    fn is_busy(&self) -> bool {
        self.0.as_ref().is_some_and(|h| !h.is_finished())
    }

    fn abort(&mut self) {
        if let Some(prev) = self.0.take() {
            prev.abort();
        }
    }
}

impl Drop for TaskSlot {
    fn drop(&mut self) {
        self.abort();
    }
}

#[derive(Clone)]
struct ActiveDiagHandle {
    operation_id: String,
    cancel_flag: Arc<AtomicBool>,
    submit_watch: watch::Receiver<Option<Result<(), String>>>,
}

enum InternalMsg {
    TriggerRefresh,
    RefreshSucceeded {
        rows: Vec<protocol::Row>,
        details: HashMap<String, protocol::InstanceDetails>,
    },
    RefreshFinished,
    LogPollDone {
        gen: u64,
        source: String,
        session: Option<String>,
        chunk: LogChunkResult,
    },
    TuiLogPollDone {
        gen: u64,
        chunk: LogChunkResult,
    },
    PrefSaveFinished,
}

struct ActorState {
    active_instance: Option<String>,
    rows: Vec<protocol::Row>,
    auto_start_done: bool,
    refresh_queued: bool,
    active_diag: Option<ActiveDiagHandle>,
    explain_gen: Arc<AtomicU64>,
    fake_ip_gen: Arc<AtomicU64>,
    pref_epoch: Arc<AtomicU64>,
    log_source: Option<String>,
    log_session: Option<String>,
    log_cursor: Option<LogCursor>,
    log_partial: Vec<u8>,
    log_skip_prefix: bool,
    log_gen: u64,
    tui_log_enabled: bool,
    tui_cursor: Option<LogCursor>,
    tui_partial: Vec<u8>,
    tui_skip_prefix: bool,
    tui_gen: u64,
    refresh_task: TaskSlot,
    diag_task: TaskSlot,
    log_task: TaskSlot,
    tui_log_task: TaskSlot,
    auto_start_task: TaskSlot,
    sys_info_task: TaskSlot,
    pref_save_task: Option<JoinHandle<()>>,
    pending_pref_save: Option<(crate::client::preferences::LanguageChoice, String)>,
    bg_tasks: Vec<JoinHandle<()>>,
}

impl Default for ActorState {
    fn default() -> Self {
        Self {
            active_instance: None,
            rows: Vec::new(),
            auto_start_done: false,
            refresh_queued: false,
            active_diag: None,
            explain_gen: Arc::new(AtomicU64::new(0)),
            fake_ip_gen: Arc::new(AtomicU64::new(0)),
            pref_epoch: Arc::new(AtomicU64::new(0)),
            log_source: None,
            log_session: None,
            log_cursor: None,
            log_partial: Vec::new(),
            log_skip_prefix: false,
            log_gen: 0,
            tui_log_enabled: false,
            tui_cursor: None,
            tui_partial: Vec::new(),
            tui_skip_prefix: false,
            tui_gen: 0,
            refresh_task: TaskSlot::default(),
            diag_task: TaskSlot::default(),
            log_task: TaskSlot::default(),
            tui_log_task: TaskSlot::default(),
            auto_start_task: TaskSlot::default(),
            sys_info_task: TaskSlot::default(),
            pref_save_task: None,
            pending_pref_save: None,
            bg_tasks: Vec::new(),
        }
    }
}

impl Drop for ActorState {
    fn drop(&mut self) {
        for handle in self.bg_tasks.drain(..) {
            handle.abort();
        }
    }
}

pub fn spawn(
    endpoint: PathBuf,
    context: crate::windows::Context,
    initial_instance: Option<String>,
    mut cmd_rx: mpsc::Receiver<UiCommand>,
    event_tx: mpsc::Sender<BackendEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        tui_log::begin_session(&context.home);
        let activity_log = tui_log::Log::frontend(&context.home).ok().map(Arc::new);
        if let Some(log) = &activity_log {
            log.write("tui", "Astra TUI v2 started");
        }

        let (int_tx, mut int_rx) = mpsc::channel::<InternalMsg>(INT_CHANNEL_CAP);
        let mut state = ActorState::default();
        state.active_instance = initial_instance;

        let mut ticker = tokio::time::interval(REFRESH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        trigger_refresh(&endpoint, &mut state, &event_tx, &int_tx, true);

        loop {
            state.bg_tasks.retain(|h| !h.is_finished());
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else { break; };
                    handle_command(
                        cmd,
                        &endpoint,
                        &context,
                        &mut state,
                        &event_tx,
                        &int_tx,
                        &activity_log,
                    );
                }
                msg = int_rx.recv() => {
                    let Some(msg) = msg else { break; };
                    match msg {
                        InternalMsg::TriggerRefresh => {
                            trigger_refresh(&endpoint, &mut state, &event_tx, &int_tx, true);
                        }
                        InternalMsg::RefreshSucceeded { rows, details } => {
                            state.rows = rows.clone();
                            if !state.auto_start_done {
                                state.auto_start_done = true;
                                if !crate::client::startup_instances::candidates(&rows, &details).is_empty() {
                                    let ep = endpoint.clone();
                                    let etx = event_tx.clone();
                                    let itx = int_tx.clone();
                                    let log = activity_log.clone();
                                    state.auto_start_task.replace(tokio::spawn(async move {
                                        run_interactive_auto_start(ep, etx, itx, log, rows, details).await;
                                    }));
                                }
                            }
                        }
                        InternalMsg::RefreshFinished => {
                            if state.refresh_queued {
                                state.refresh_queued = false;
                                trigger_refresh(&endpoint, &mut state, &event_tx, &int_tx, true);
                            }
                        }
                        InternalMsg::LogPollDone { gen, source, session, chunk } => {
                            if gen != state.log_gen || state.log_source.as_deref() != Some(source.as_str()) || state.log_session != session {
                                continue;
                            }
                            if let LogChunkResult::Data {
                                bytes,
                                cursor: next_cursor,
                                reset,
                                skip_prefix,
                            } = chunk
                            {
                                if reset {
                                    state.log_partial.clear();
                                    state.log_skip_prefix = skip_prefix;
                                }
                                state.log_cursor = Some(next_cursor);
                                let lines = decode_lines(&bytes, &mut state.log_partial, &mut state.log_skip_prefix);
                                if reset || !lines.is_empty() {
                                    let _ = event_tx.try_send(BackendEvent::LogsAppended {
                                        source,
                                        lines,
                                        reset,
                                    });
                                }
                            }
                        }
                        InternalMsg::TuiLogPollDone { gen, chunk } => {
                            if gen != state.tui_gen || !state.tui_log_enabled {
                                continue;
                            }
                            if let LogChunkResult::Data {
                                bytes,
                                cursor: next_cursor,
                                reset,
                                skip_prefix,
                            } = chunk
                            {
                                if reset {
                                    state.tui_partial.clear();
                                    state.tui_skip_prefix = skip_prefix;
                                }
                                state.tui_cursor = Some(next_cursor);
                                let lines = decode_lines(&bytes, &mut state.tui_partial, &mut state.tui_skip_prefix);
                                if !lines.is_empty() {
                                    let _ = event_tx.try_send(BackendEvent::TuiLogUpdated { lines });
                                }
                            }
                        }
                        InternalMsg::PrefSaveFinished => {
                            state.pref_save_task = None;
                            if let Some((language, terminal)) = state.pending_pref_save.take() {
                                enqueue_pref_save(
                                    &context,
                                    &mut state,
                                    &event_tx,
                                    &int_tx,
                                    language,
                                    terminal,
                                );
                            }
                        }
                    }
                }
                _ = ticker.tick() => {
                    trigger_refresh(&endpoint, &mut state, &event_tx, &int_tx, false);
                    spawn_log_poll(&context.home, &mut state, &int_tx, false);
                    spawn_tui_log_poll(&context.home, &mut state, &int_tx, false);
                }
            }
        }
        drain_pref_save(&context, &mut state, &event_tx).await;
    })
}

fn trigger_refresh(
    endpoint: &Path,
    state: &mut ActorState,
    event_tx: &mpsc::Sender<BackendEvent>,
    int_tx: &mpsc::Sender<InternalMsg>,
    force: bool,
) {
    if state.refresh_task.is_busy() {
        if force {
            state.refresh_queued = true;
        }
        return;
    }
    state.refresh_queued = false;
    let endpoint = endpoint.to_owned();
    let preferred = state.active_instance.clone();
    let event_tx = event_tx.clone();
    let int_tx = int_tx.clone();
    state.refresh_task.replace(tokio::spawn(async move {
        let snap = match protocol::instances(&endpoint).await {
            Ok(snap) => snap,
            Err(err) => {
                let _ = event_tx
                    .send(BackendEvent::ManagerOffline {
                        error: format!("{err:#}"),
                    })
                    .await;
                let _ = int_tx.try_send(InternalMsg::RefreshFinished);
                return;
            }
        };
        let details = snap.details.unwrap_or_default();
        let rows = snap.rows;
        let _ = int_tx
            .send(InternalMsg::RefreshSucceeded {
                rows: rows.clone(),
                details: details.clone(),
            })
            .await;

        let target = preferred
            .filter(|name| rows.iter().any(|r| &r.instance.name == name))
            .or_else(|| {
                rows.iter()
                    .find(|r| r.instance.kind == CoreKind::Core && r.pid.is_some())
                    .or_else(|| rows.iter().find(|r| r.pid.is_some()))
                    .or_else(|| rows.first())
                    .map(|r| r.instance.name.clone())
            });

        let _ = event_tx
            .send(BackendEvent::InstancesUpdated {
                rows: rows.clone(),
                details: details.clone(),
            })
            .await;

        if let Some(name) = target {
            if let Some(row) = rows.iter().find(|r| r.instance.name == name) {
                let detail = details.get(&name);
                if row.pid.is_none() {
                    let _ = event_tx
                        .send(BackendEvent::CoreOffline {
                            instance: name,
                            reason: None,
                        })
                        .await;
                } else if row.instance.kind == CoreKind::Core {
                    if let Some(sock) = detail.and_then(|d| d.control_socket.as_deref()) {
                        let boot_id = detail.and_then(|d| d.boot_id.as_deref());
                        match core_link::runtime_view(sock, row.pid, boot_id).await {
                            Ok(view) => {
                                let _ = event_tx
                                    .send(BackendEvent::RuntimeUpdated {
                                        instance: name,
                                        view: Box::new(view),
                                    })
                                    .await;
                            }
                            Err(err) => {
                                let _ = event_tx
                                    .send(BackendEvent::CoreOffline {
                                        instance: name,
                                        reason: Some(format!("{err:#}")),
                                    })
                                    .await;
                            }
                        }
                    }
                } else if row.instance.kind == CoreKind::Server {
                    if let Ok(mon) = core_link::monitor_snapshot(
                        &name,
                        row.instance.kind,
                        row.pid,
                        detail.and_then(|d| d.control_socket.as_deref()),
                    )
                    .await
                    {
                        let _ = event_tx
                            .send(BackendEvent::MonitorUpdated {
                                instance: name,
                                snapshot: Box::new(mon),
                            })
                            .await;
                    }
                }
            }
        }
        let _ = int_tx.try_send(InternalMsg::RefreshFinished);
    }));
}

fn spawn_log_poll(
    home: &Path,
    state: &mut ActorState,
    int_tx: &mpsc::Sender<InternalMsg>,
    force: bool,
) {
    let Some(source) = state.log_source.clone() else {
        return;
    };
    if !force && state.log_task.is_busy() {
        return;
    }
    let resolved = resolve_log_source(&source, &state.rows);
    let home_owned = home.to_owned();
    let session = state.log_session.clone();
    let cursor = state.log_cursor.clone();
    let gen = state.log_gen;
    let int_tx = int_tx.clone();
    state.log_task.replace(tokio::spawn(async move {
        let session_for_read = session.clone();
        if let Ok(Ok(chunk)) = tokio::task::spawn_blocking(move || {
            read_log_chunk(&home_owned, &resolved, session_for_read.as_deref(), cursor.as_ref())
        })
        .await
        {
            let _ = int_tx
                .send(InternalMsg::LogPollDone {
                    gen,
                    source,
                    session,
                    chunk,
                })
                .await;
        }
    }));
}

fn spawn_tui_log_poll(
    home: &Path,
    state: &mut ActorState,
    int_tx: &mpsc::Sender<InternalMsg>,
    force: bool,
) {
    if !state.tui_log_enabled {
        return;
    }
    if !force && state.tui_log_task.is_busy() {
        return;
    }
    let home_owned = home.to_owned();
    let cursor = state.tui_cursor.clone();
    let gen = state.tui_gen;
    let int_tx = int_tx.clone();
    state.tui_log_task.replace(tokio::spawn(async move {
        if let Ok(Ok(chunk)) = tokio::task::spawn_blocking(move || {
            read_log_chunk(&home_owned, "tui", None, cursor.as_ref())
        })
        .await
        {
            let _ = int_tx
                .send(InternalMsg::TuiLogPollDone { gen, chunk })
                .await;
        }
    }));
}

async fn run_interactive_auto_start(
    endpoint: PathBuf,
    event_tx: mpsc::Sender<BackendEvent>,
    int_tx: mpsc::Sender<InternalMsg>,
    activity_log: Option<Arc<tui_log::Log>>,
    initial_rows: Vec<protocol::Row>,
    initial_details: HashMap<String, protocol::InstanceDetails>,
) {
    let mut queue = crate::client::startup_instances::candidates(&initial_rows, &initial_details);
    while let Some(name) = queue.pop_front() {
        let Ok(current) = protocol::instances(&endpoint).await else {
            break;
        };
        let details = current.details.unwrap_or_default();
        let still_selected = current.rows.iter().any(|row| {
            row.instance.name == name
                && crate::client::startup_instances::selected(row, &details)
        });
        if !still_selected {
            continue;
        }
        if let Some(log) = &activity_log {
            log.write("auto-start", &format!("Auto-starting {name}"));
        }
        match protocol::execute(
            &endpoint,
            v2::Command::Start {
                instance: name.clone(),
            },
        )
        .await
        {
            Ok(ResponseBody::StartOutcome(StartOutcome::Started { message })) => {
                let _ = event_tx
                    .send(BackendEvent::Toast { ok: true, message })
                    .await;
                let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
            }
            Ok(ResponseBody::StartOutcome(StartOutcome::ConfigRegenerated(doc))) => {
                let _ = event_tx
                    .send(BackendEvent::ConfigRegenerated {
                        instance: name.clone(),
                        message: format!("{name}: configuration regenerated"),
                    })
                    .await;
                let _ = event_tx
                    .send(BackendEvent::CoreDocLoaded {
                        instance: name,
                        doc: Ok(LoadedDoc {
                            instance: doc.instance,
                            kind: DocKind::Core,
                            path: doc.path,
                            original: doc.text.clone(),
                            text: doc.text,
                            revision: doc.revision,
                            writable: true,
                        }),
                    })
                    .await;
                let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
            }
            Ok(ResponseBody::StartOutcome(StartOutcome::StaleSession { message })) => {
                let _ = event_tx
                    .send(BackendEvent::StaleSessionPrompt {
                        instance: name,
                        message,
                    })
                    .await;
            }
            Ok(_) => {
                let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
            }
            Err(err) => {
                let msg = format!("{err:#}");
                if needs_elevation(&msg) {
                    let _ = event_tx
                        .send(BackendEvent::ElevationRequired {
                            instance: name,
                            message: msg,
                            expected_pid: None,
                        })
                        .await;
                } else {
                    let _ = event_tx
                        .send(BackendEvent::Toast {
                            ok: false,
                            message: msg,
                        })
                        .await;
                }
            }
        }
    }
}

fn handle_command(
    cmd: UiCommand,
    endpoint: &Path,
    context: &crate::windows::Context,
    state: &mut ActorState,
    event_tx: &mpsc::Sender<BackendEvent>,
    int_tx: &mpsc::Sender<InternalMsg>,
    activity_log: &Option<Arc<tui_log::Log>>,
) {
    match cmd {
        UiCommand::Refresh => {
            trigger_refresh(endpoint, state, event_tx, int_tx, true);
        }
        UiCommand::SelectInstance(inst) => {
            state.active_instance = Some(inst);
            state.explain_gen.fetch_add(1, Ordering::AcqRel);
            state.fake_ip_gen.fetch_add(1, Ordering::AcqRel);
            trigger_refresh(endpoint, state, event_tx, int_tx, true);
        }
        UiCommand::CreateInstance { name, kind } => {
            spawn_manager_op(
                endpoint,
                event_tx,
                int_tx,
                activity_log,
                format!("Creating {name}..."),
                v2::Command::Create { name, kind },
            );
        }
        UiCommand::AddInstance { name, kind, config } => {
            spawn_manager_op(
                endpoint,
                event_tx,
                int_tx,
                activity_log,
                format!("Adding {name}..."),
                v2::Command::Add { name, kind, config },
            );
        }
        UiCommand::RemoveInstance { instance } => {
            spawn_manager_op(
                endpoint,
                event_tx,
                int_tx,
                activity_log,
                format!("Removing {instance}..."),
                v2::Command::Remove { instance },
            );
        }
        UiCommand::StartInstance { instance } => {
            spawn_start(
                endpoint,
                event_tx,
                int_tx,
                activity_log,
                instance,
                false,
            );
        }
        UiCommand::ForceStartInstance { instance } => {
            spawn_start(
                endpoint,
                event_tx,
                int_tx,
                activity_log,
                instance,
                true,
            );
        }
        UiCommand::StopInstance { instance } => {
            spawn_manager_op(
                endpoint,
                event_tx,
                int_tx,
                activity_log,
                format!("Stopping {instance}..."),
                v2::Command::Stop { instance },
            );
        }
        UiCommand::RestartInstance { instance } => {
            spawn_manager_op(
                endpoint,
                event_tx,
                int_tx,
                activity_log,
                format!("Restarting {instance}..."),
                v2::Command::Restart { instance },
            );
        }
        UiCommand::ReloadInstance { instance } => {
            spawn_manager_op(
                endpoint,
                event_tx,
                int_tx,
                activity_log,
                format!("Reloading {instance}..."),
                v2::Command::Reload { instance },
            );
        }
        UiCommand::ValidateInstance { instance } => {
            spawn_manager_op(
                endpoint,
                event_tx,
                int_tx,
                activity_log,
                format!("Validating {instance}..."),
                v2::Command::Validate { instance },
            );
        }
        UiCommand::CloneConfig {
            instance,
            destination,
        } => {
            spawn_manager_op(
                endpoint,
                event_tx,
                int_tx,
                activity_log,
                format!("Cloning config for {instance}..."),
                v2::Command::CloneConfig {
                    instance,
                    destination,
                },
            );
        }
        UiCommand::SetConfigPath { instance, path } => {
            spawn_manager_op(
                endpoint,
                event_tx,
                int_tx,
                activity_log,
                format!("Updating config path for {instance}..."),
                v2::Command::SetConfig { instance, path },
            );
        }
        UiCommand::ShutdownAll => {
            spawn_manager_op(
                endpoint,
                event_tx,
                int_tx,
                activity_log,
                "Shutting down all instances...".into(),
                v2::Command::Shutdown,
            );
        }
        UiCommand::SetMode { instance, mode } => {
            spawn_runtime_cmd(
                endpoint,
                event_tx,
                int_tx,
                instance,
                RuntimeCmd::SetMode(mode),
                format!("Mode -> {mode:?}"),
            );
        }
        UiCommand::SetSystemProxy { instance, enabled } => {
            spawn_runtime_cmd(
                endpoint,
                event_tx,
                int_tx,
                instance,
                RuntimeCmd::SystemProxy(enabled),
                format!("SysProxy -> {}", if enabled { "ON" } else { "OFF" }),
            );
        }
        UiCommand::SetTun { instance, enabled } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            tokio::spawn(async move {
                let _ = event_tx
                    .send(BackendEvent::Busy(Some(format!(
                        "TUN -> {}",
                        if enabled { "ON" } else { "OFF" }
                    ))))
                    .await;
                let res = async {
                    let (pid, sock, boot_id) = core_link::resolve_socket(&endpoint, &instance).await?;
                    if enabled {
                        match protocol::request(
                            &endpoint,
                            v2::RequestBody::Local(v2::LocalCommand::EnableTun {
                                instance: instance.clone(),
                                expected_pid: pid,
                            }),
                        )
                        .await
                        {
                            Ok(body) => {
                                let _ = protocol::decode_runtime_snapshot(body)?;
                                Ok(None)
                            }
                            Err(err) => {
                                let msg = format!("{err:#}");
                                if needs_elevation(&msg) {
                                    Ok(Some((msg, pid)))
                                } else {
                                    Err(err)
                                }
                            }
                        }
                    } else {
                        core_link::runtime_cmd(
                            &sock,
                            RuntimeCmd::Tun(false),
                            pid,
                            boot_id.as_deref(),
                        )
                        .await?;
                        Ok(None)
                    }
                }
                .await;
                let _ = event_tx.send(BackendEvent::Busy(None)).await;
                match res {
                    Ok(None) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: true,
                                message: format!("TUN {}", if enabled { "enabled" } else { "disabled" }),
                            })
                            .await;
                        let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
                    }
                    Ok(Some((message, expected_pid))) => {
                        let _ = event_tx
                            .send(BackendEvent::ElevationRequired {
                                instance,
                                message,
                                expected_pid,
                            })
                            .await;
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            });
        }
        UiCommand::SetAllowLan { instance, enabled } => {
            spawn_runtime_cmd(
                endpoint,
                event_tx,
                int_tx,
                instance,
                RuntimeCmd::AllowLan(enabled),
                format!("Allow LAN -> {}", if enabled { "ON" } else { "OFF" }),
            );
        }
        UiCommand::SelectMember {
            instance,
            group,
            member,
        } => {
            spawn_runtime_cmd(
                endpoint,
                event_tx,
                int_tx,
                instance,
                RuntimeCmd::Select {
                    group: group.clone(),
                    member: member.clone(),
                },
                format!("{group} -> {member}"),
            );
        }
        UiCommand::TestGroup { instance, group } => {
            spawn_runtime_cmd(
                endpoint,
                event_tx,
                int_tx,
                instance,
                RuntimeCmd::TestGroup(group.clone()),
                format!("Tested {group}"),
            );
        }
        UiCommand::SetChain {
            instance,
            group,
            members,
        } => {
            spawn_runtime_cmd(
                endpoint,
                event_tx,
                int_tx,
                instance,
                RuntimeCmd::SetChain {
                    group: group.clone(),
                    members,
                },
                format!("Updated relay chain for {group}"),
            );
        }
        UiCommand::Disconnect {
            instance,
            boot_id,
            id,
        } => {
            spawn_disconnect(endpoint, event_tx, int_tx, instance, boot_id, id);
        }
        UiCommand::ExplainRoute { instance, request } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let seq = state.explain_gen.fetch_add(1, Ordering::AcqRel) + 1;
            let gen_ref = state.explain_gen.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let res = async {
                    let (pid, sock, boot_id) = core_link::resolve_socket(&endpoint, &instance).await?;
                    let exp = core_link::explain_route(&sock, pid, boot_id.as_deref(), request).await?;
                    Ok::<_, anyhow::Error>((boot_id, exp))
                }
                .await;
                if gen_ref.load(Ordering::Acquire) != seq {
                    return;
                }
                match res {
                    Ok((boot_id, exp)) => {
                        let _ = event_tx
                            .send(BackendEvent::RouteExplainedScoped {
                                instance,
                                boot_id,
                                seq,
                                explanation: Box::new(exp),
                            })
                            .await;
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::FakeIpLookup {
            instance,
            addresses,
        } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let seq = state.fake_ip_gen.fetch_add(1, Ordering::AcqRel) + 1;
            let gen_ref = state.fake_ip_gen.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let addr_strs: Vec<String> = addresses.iter().map(ToString::to_string).collect();
                let res = async {
                    let (_pid, sock, boot_id) = core_link::resolve_socket(&endpoint, &instance).await?;
                    let reply =
                        core_link::fake_ip_lookup(&sock, &instance, boot_id.as_deref(), addr_strs)
                            .await?;
                    Ok::<_, anyhow::Error>((boot_id, reply))
                }
                .await;
                if gen_ref.load(Ordering::Acquire) != seq {
                    return;
                }
                match res {
                    Ok((boot_id, reply)) => {
                        let _ = event_tx
                            .send(BackendEvent::FakeIpResolvedScoped {
                                instance,
                                boot_id,
                                seq,
                                reply: Box::new(reply),
                            })
                            .await;
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::SetLogLevel { instance, level } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                match protocol::execute(
                    &endpoint,
                    v2::Command::SetLogLevel {
                        instance: instance.clone(),
                        level,
                    },
                )
                .await
                {
                    Ok(body) => {
                        let msg = protocol::done_message(body)
                            .unwrap_or_else(|_| format!("Log level -> {}", level.as_str()));
                        let _ = event_tx
                            .send(BackendEvent::LogLevelUpdated { instance, level })
                            .await;
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: true,
                                message: msg,
                            })
                            .await;
                        let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::UpdateSubscriptions { instance } => {
            spawn_manager_op(
                endpoint,
                event_tx,
                int_tx,
                activity_log,
                format!("Updating subscriptions ({instance})..."),
                v2::Command::UpdateSubscriptions { instance },
            );
        }
        UiCommand::ExitProbe {
            instance,
            outbound,
            ip,
        } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let _ = event_tx
                    .send(BackendEvent::Busy(Some(format!("Probing {outbound}..."))))
                    .await;
                let res = protocol::exit_probe(
                    &endpoint,
                    instance.clone(),
                    outbound.clone(),
                    ip,
                    Some(Duration::from_secs(60)),
                )
                .await;
                let _ = event_tx.send(BackendEvent::Busy(None)).await;
                match res {
                    Ok(probe) => {
                        let _ = event_tx
                            .send(BackendEvent::ExitProbeFinished(ExitProbeResult {
                                instance,
                                outbound: probe.outbound,
                                connect_ms: probe.connect_ms,
                                elapsed_ms: probe.elapsed_ms,
                                ip: probe.ip.map(|addr| addr.to_string()),
                                error: probe.error,
                            }))
                            .await;
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::ExitProbeFinished(ExitProbeResult {
                                instance,
                                outbound,
                                connect_ms: None,
                                elapsed_ms: 0,
                                ip: None,
                                error: Some(format!("{err:#}")),
                            }))
                            .await;
                    }
                }
            }));
        }
        UiCommand::GroupDiagnostics { instance, targets } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let _ = event_tx
                    .send(BackendEvent::Busy(Some(format!(
                        "Running diagnostics ({instance})..."
                    ))))
                    .await;
                let res = protocol::execute(
                    &endpoint,
                    v2::Command::Diagnostics {
                        instance: instance.clone(),
                        targets,
                    },
                )
                .await;
                let _ = event_tx.send(BackendEvent::Busy(None)).await;
                match res {
                    Ok(ResponseBody::Diagnostics(val)) => {
                        match serde_json::from_value::<astra_model::diagnostics::Report>(val) {
                            Ok(report) => {
                                let count = report.probes.len();
                                let _ = event_tx
                                    .send(BackendEvent::GroupDiagnosticsFinished {
                                        instance,
                                        report: Box::new(report),
                                    })
                                    .await;
                                let _ = event_tx
                                    .send(BackendEvent::Toast {
                                        ok: true,
                                        message: format!("Diagnostics complete ({count} probes)"),
                                    })
                                    .await;
                            }
                            Err(err) => {
                                let _ = event_tx
                                    .send(BackendEvent::Toast {
                                        ok: false,
                                        message: format!("Decode diagnostics: {err}"),
                                    })
                                    .await;
                            }
                        }
                    }
                    Ok(other) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("Unexpected diagnostics reply: {other:?}"),
                            })
                            .await;
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::NetworkDiagnostics { instance, request } => {
            let label = format!("{}", request.probe);
            start_diag_job(
                endpoint,
                state,
                event_tx,
                label,
                DiagSubmitKind::Single { instance, request },
            );
        }
        UiCommand::NetworkDiagnosticsBatch { instance, request } => {
            let count = request.projects.len();
            start_diag_job(
                endpoint,
                state,
                event_tx,
                format!("Batch diagnostics ({count})"),
                DiagSubmitKind::Batch { instance, request },
            );
        }
        UiCommand::CancelTask { operation_id } => {
            let maybe_active = state
                .active_diag
                .as_ref()
                .filter(|h| h.operation_id == operation_id)
                .cloned();
            if let Some(active) = &maybe_active {
                active.cancel_flag.store(true, Ordering::Release);
            }
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                if let Some(active) = maybe_active {
                    let mut rx = active.submit_watch;
                    let cancelled_before_submit_error = match rx.wait_for(|v| v.is_some()).await {
                        Ok(val) => matches!(&*val, Some(Err(_))),
                        Err(_) => false,
                    };
                    if cancelled_before_submit_error {
                        return;
                    }
                }
                let client = network_diagnostics::Client::new(&endpoint);
                let cancel_id = protocol::id();
                match client.cancel(&operation_id, cancel_id).await {
                    Ok(first_page) => {
                        let mut cursor = first_page.cursor.clone();
                        let mut has_more = first_page.has_more;
                        let mut final_state = first_page.state;
                        let mut final_message = first_page.message.clone();
                        let _ = event_tx
                            .send(BackendEvent::DiagReportUpdated(Box::new(first_page)))
                            .await;
                        let mut retries: u32 = 0;
                        while has_more {
                            match client.report(&operation_id, Some(cursor.clone())).await {
                                Ok(page) => {
                                    retries = 0;
                                    cursor = page.cursor.clone();
                                    has_more = page.has_more;
                                    final_state = page.state;
                                    final_message = page.message.clone();
                                    let _ = event_tx
                                        .send(BackendEvent::DiagReportUpdated(Box::new(page)))
                                        .await;
                                }
                                Err(err) => {
                                    retries += 1;
                                    if retries >= MAX_DIAG_POLL_RETRIES {
                                        let _ = event_tx
                                            .send(BackendEvent::DiagFailed {
                                                operation_id: operation_id.clone(),
                                                message: format!(
                                                    "Diagnostic report failed after cancel: {err:#}"
                                                ),
                                            })
                                            .await;
                                        return;
                                    }
                                    tokio::time::sleep(DIAG_POLL_INTERVAL).await;
                                }
                            }
                        }
                        let (ok, toast_msg) = match final_state {
                            NetworkState::Cancelled | NetworkState::Interrupted => {
                                (true, "Diagnostic task cancelled".to_owned())
                            }
                            NetworkState::Complete => (
                                true,
                                if final_message.is_empty() {
                                    "Diagnostic task completed".to_owned()
                                } else {
                                    final_message
                                },
                            ),
                            _ => (
                                false,
                                if final_message.is_empty() {
                                    format!("Diagnostic finished: {final_state:?}")
                                } else {
                                    final_message
                                },
                            ),
                        };
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok,
                                message: toast_msg,
                            })
                            .await;
                    }
                    Err(err) => {
                        if let Ok(page) = client.report(&operation_id, None).await {
                            if page.state.terminal() {
                                let mut cursor = page.cursor.clone();
                                let mut has_more = page.has_more;
                                let st = page.state;
                                let _ = event_tx
                                    .send(BackendEvent::DiagReportUpdated(Box::new(page)))
                                    .await;
                                while has_more {
                                    match client.report(&operation_id, Some(cursor.clone())).await {
                                        Ok(next) => {
                                            cursor = next.cursor.clone();
                                            has_more = next.has_more;
                                            let _ = event_tx
                                                .send(BackendEvent::DiagReportUpdated(Box::new(next)))
                                                .await;
                                        }
                                        Err(_) => break,
                                    }
                                }
                                let _ = event_tx
                                    .send(BackendEvent::Toast {
                                        ok: st == NetworkState::Complete
                                            || st == NetworkState::Cancelled,
                                        message: format!("Diagnostic already terminated ({st:?})"),
                                    })
                                    .await;
                                return;
                            }
                        }
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::QueryNetworkState => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                match protocol::query(&endpoint, v2::Query::NetworkState).await {
                    Ok(ResponseBody::NetworkState(snapshot)) => {
                        let _ = event_tx
                            .send(BackendEvent::NetworkStateUpdated(Box::new(snapshot)))
                            .await;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::FetchMonitor { instance } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let res = async {
                    let snap = protocol::instances(&endpoint).await?;
                    let row = snap
                        .rows
                        .into_iter()
                        .find(|r| r.instance.name == instance)
                        .ok_or_else(|| anyhow::anyhow!("Unknown instance {instance}"))?;
                    let detail = snap.details.and_then(|mut m| m.remove(&instance));
                    core_link::monitor_snapshot(
                        &instance,
                        row.instance.kind,
                        row.pid,
                        detail.and_then(|d| d.control_socket).as_deref(),
                    )
                    .await
                }
                .await;
                match res {
                    Ok(mon) => {
                        let _ = event_tx
                            .send(BackendEvent::MonitorUpdated {
                                instance,
                                snapshot: Box::new(mon),
                            })
                            .await;
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::LoadCoreDoc { instance } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let res = match protocol::query(
                    &endpoint,
                    v2::Query::Document {
                        instance: instance.clone(),
                    },
                )
                .await
                {
                    Ok(ResponseBody::Document(doc)) => Ok(LoadedDoc {
                        instance: instance.clone(),
                        kind: DocKind::Core,
                        path: doc.path,
                        original: doc.text.clone(),
                        text: doc.text,
                        revision: doc.revision,
                        writable: true,
                    }),
                    Ok(other) => Err(format!("Unexpected document reply: {other:?}")),
                    Err(err) => Err(format!("{err:#}")),
                };
                let _ = event_tx
                    .send(BackendEvent::CoreDocLoaded { instance, doc: res })
                    .await;
            }));
        }
        UiCommand::LoadRoutingDoc { instance } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let res = match protocol::query(
                    &endpoint,
                    v2::Query::RoutingDocument {
                        instance: instance.clone(),
                    },
                )
                .await
                {
                    Ok(ResponseBody::Document(doc)) => Ok(LoadedDoc {
                        instance: instance.clone(),
                        kind: DocKind::Routing,
                        path: doc.path,
                        original: doc.text.clone(),
                        text: doc.text,
                        revision: doc.revision,
                        writable: true,
                    }),
                    Ok(other) => Err(format!("Unexpected routing reply: {other:?}")),
                    Err(err) => Err(format!("{err:#}")),
                };
                let _ = event_tx
                    .send(BackendEvent::RoutingDocLoaded { instance, doc: res })
                    .await;
            }));
        }
        UiCommand::LoadNodeSources { instance } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let res = protocol::node_sources(&endpoint, instance.clone())
                    .await
                    .map_err(|e| format!("{e:#}"));
                let _ = event_tx
                    .send(BackendEvent::NodeSourcesLoaded {
                        instance,
                        sources: res,
                    })
                    .await;
            }));
        }
        UiCommand::LoadNodesDoc { instance, path } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let res = match protocol::nodes_document(&endpoint, instance.clone(), path.clone())
                    .await
                {
                    Ok(doc) => Ok(LoadedDoc {
                        instance: instance.clone(),
                        kind: DocKind::Nodes(Some(doc.path.clone())),
                        path: doc.path,
                        original: doc.text.clone(),
                        text: doc.text,
                        revision: doc.revision,
                        writable: doc.writable,
                    }),
                    Err(err) => Err(format!("{err:#}")),
                };
                let _ = event_tx
                    .send(BackendEvent::NodesDocLoaded { instance, doc: res })
                    .await;
            }));
        }
        UiCommand::LoadNodeTags { instance } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                if let Ok(tags) = protocol::node_tags(&endpoint, instance.clone()).await {
                    let _ = event_tx
                        .send(BackendEvent::NodeTagsLoaded { instance, tags })
                        .await;
                }
            }));
        }
        UiCommand::LoadSubscriptionNodes { instance } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                if let Ok(nodes) = protocol::subscription_nodes(&endpoint, instance.clone()).await {
                    let _ = event_tx
                        .send(BackendEvent::SubscriptionNodesLoaded { instance, nodes })
                        .await;
                }
            }));
        }
        UiCommand::SaveConfig {
            instance,
            original,
            text,
        } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let _ = event_tx
                    .send(BackendEvent::Busy(Some(format!("Saving {instance}..."))))
                    .await;
                let res = protocol::save_document(&endpoint, instance.clone(), original, text).await;
                let _ = event_tx.send(BackendEvent::Busy(None)).await;
                match res {
                    Ok(message) => {
                        let _ = event_tx
                            .send(BackendEvent::SaveCompleted {
                                instance: instance.clone(),
                                kind: DocKind::Core,
                                ok: true,
                                message,
                            })
                            .await;
                        if let Ok(ResponseBody::Document(doc)) = protocol::query(
                            &endpoint,
                            v2::Query::Document {
                                instance: instance.clone(),
                            },
                        )
                        .await
                        {
                            let _ = event_tx
                                .send(BackendEvent::CoreDocLoaded {
                                    instance,
                                    doc: Ok(LoadedDoc {
                                        instance: doc.instance,
                                        kind: DocKind::Core,
                                        path: doc.path,
                                        original: doc.text.clone(),
                                        text: doc.text,
                                        revision: doc.revision,
                                        writable: true,
                                    }),
                                })
                                .await;
                        }
                        let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::SaveCompleted {
                                instance,
                                kind: DocKind::Core,
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::SaveRouting {
            instance,
            original,
            text,
        } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let _ = event_tx
                    .send(BackendEvent::Busy(Some(format!(
                        "Saving routing ({instance})..."
                    ))))
                    .await;
                let res =
                    protocol::save_routing_document(&endpoint, instance.clone(), original, text)
                        .await;
                let _ = event_tx.send(BackendEvent::Busy(None)).await;
                match res {
                    Ok(message) => {
                        let _ = event_tx
                            .send(BackendEvent::SaveCompleted {
                                instance: instance.clone(),
                                kind: DocKind::Routing,
                                ok: true,
                                message,
                            })
                            .await;
                        if let Ok(ResponseBody::Document(doc)) = protocol::query(
                            &endpoint,
                            v2::Query::RoutingDocument {
                                instance: instance.clone(),
                            },
                        )
                        .await
                        {
                            let _ = event_tx
                                .send(BackendEvent::RoutingDocLoaded {
                                    instance: instance.clone(),
                                    doc: Ok(LoadedDoc {
                                        instance,
                                        kind: DocKind::Routing,
                                        path: doc.path,
                                        original: doc.text.clone(),
                                        text: doc.text,
                                        revision: doc.revision,
                                        writable: true,
                                    }),
                                })
                                .await;
                        }
                        let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::SaveCompleted {
                                instance,
                                kind: DocKind::Routing,
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::SaveNodes {
            instance,
            path,
            original,
            text,
        } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let _ = event_tx
                    .send(BackendEvent::Busy(Some(format!(
                        "Saving nodes ({instance})..."
                    ))))
                    .await;
                let res = protocol::save_nodes_document(
                    &endpoint,
                    instance.clone(),
                    path.clone(),
                    original,
                    text,
                )
                .await;
                let _ = event_tx.send(BackendEvent::Busy(None)).await;
                match res {
                    Ok(message) => {
                        let _ = event_tx
                            .send(BackendEvent::SaveCompleted {
                                instance: instance.clone(),
                                kind: DocKind::Nodes(path.clone()),
                                ok: true,
                                message,
                            })
                            .await;
                        if let Ok(doc) =
                            protocol::nodes_document(&endpoint, instance.clone(), path).await
                        {
                            let _ = event_tx
                                .send(BackendEvent::NodesDocLoaded {
                                    instance: instance.clone(),
                                    doc: Ok(LoadedDoc {
                                        instance: instance.clone(),
                                        kind: DocKind::Nodes(Some(doc.path.clone())),
                                        path: doc.path,
                                        original: doc.text.clone(),
                                        text: doc.text,
                                        revision: doc.revision,
                                        writable: doc.writable,
                                    }),
                                })
                                .await;
                        }
                        if let Ok(tags) = protocol::node_tags(&endpoint, instance.clone()).await {
                            let _ = event_tx
                                .send(BackendEvent::NodeTagsLoaded { instance, tags })
                                .await;
                        }
                        let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::SaveCompleted {
                                instance,
                                kind: DocKind::Nodes(path),
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::SaveBundle { instance, files } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let _ = event_tx
                    .send(BackendEvent::Busy(Some(format!(
                        "Saving bundle ({instance})..."
                    ))))
                    .await;
                let res = protocol::save_bundle(&endpoint, instance.clone(), files).await;
                let _ = event_tx.send(BackendEvent::Busy(None)).await;
                match res {
                    Ok(message) => {
                        let _ = event_tx
                            .send(BackendEvent::SaveCompleted {
                                instance,
                                kind: DocKind::Core,
                                ok: true,
                                message,
                            })
                            .await;
                        let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::SaveCompleted {
                                instance,
                                kind: DocKind::Core,
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::ImportConfig { instance, input } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let _ = event_tx
                    .send(BackendEvent::Busy(Some("Importing configuration...".into())))
                    .await;
                let res = async {
                    let snap = protocol::instances(&endpoint).await?;
                    let row = snap
                        .rows
                        .into_iter()
                        .find(|r| r.instance.name == instance)
                        .ok_or_else(|| anyhow::anyhow!("Unknown instance {instance}"))?;
                    let doc = match protocol::query(
                        &endpoint,
                        v2::Query::Document {
                            instance: instance.clone(),
                        },
                    )
                    .await?
                    {
                        ResponseBody::Document(d) => d,
                        other => anyhow::bail!("Unexpected document reply: {other:?}"),
                    };
                    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                    let doc_text = doc.text.clone();
                    let imported = tokio::task::spawn_blocking(move || -> anyhow::Result<crate::app::import::ImportedConfig> {
                        if let Ok(path) = crate::app::import::path(&input, &cwd) {
                            if path.is_file() {
                                return crate::app::import::import_config(&path, row.instance.kind, &doc_text);
                            }
                        }
                        anyhow::ensure!(
                            row.instance.kind == CoreKind::Core,
                            "Inline import requires a Core instance"
                        );
                        if astra_convert::share::is_share(&input) {
                            let converted = astra_convert::share::convert_links_nodes(&input, &Default::default())?;
                            return Ok(crate::app::import::ImportedConfig {
                                core_toml: doc_text,
                                nodes_toml: Some(converted.nodes_toml),
                                routing_toml: None,
                                warnings: converted.warnings,
                            });
                        }
                        let bundle = astra_convert::convert_bundle(
                            &input,
                            &astra_convert::Options {
                                base_dir: cwd,
                                strict_rules: true,
                                ..Default::default()
                            },
                        )?;
                        Ok(crate::app::import::ImportedConfig {
                            core_toml: bundle.core_toml,
                            nodes_toml: Some(bundle.nodes_toml),
                            routing_toml: Some(bundle.routing_toml),
                            warnings: bundle.warnings,
                        })
                    })
                    .await??;

                    let mut files = vec![v2::BundleFileWrite {
                        scope: v2::FileScope::Config,
                        path: None,
                        original: Some(doc.text),
                        text: imported.core_toml,
                    }];
                    if let Some(nodes_toml) = imported.nodes_toml {
                        files.push(v2::BundleFileWrite {
                            scope: v2::FileScope::Nodes,
                            path: None,
                            original: None,
                            text: nodes_toml,
                        });
                    }
                    if let Some(routing_toml) = imported.routing_toml {
                        files.push(v2::BundleFileWrite {
                            scope: v2::FileScope::Routing,
                            path: None,
                            original: None,
                            text: routing_toml,
                        });
                    }
                    let msg = protocol::save_bundle(&endpoint, instance.clone(), files).await?;
                    Ok::<_, anyhow::Error>((msg, imported.warnings))
                }
                .await;
                let _ = event_tx.send(BackendEvent::Busy(None)).await;
                match res {
                    Ok((msg, warnings)) => {
                        let suffix = if warnings.is_empty() {
                            String::new()
                        } else {
                            format!(" ({} warnings)", warnings.len())
                        };
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: true,
                                message: format!("{msg}{suffix}"),
                            })
                            .await;
                        let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::ImportNodes {
            instance,
            path,
            input,
            replace,
        } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let _ = event_tx
                    .send(BackendEvent::Busy(Some("Importing nodes...".into())))
                    .await;
                let res = async {
                    let current_doc =
                        protocol::nodes_document(&endpoint, instance.clone(), path.clone()).await?;
                    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                    let current_text = current_doc.text.clone();
                    let imported = tokio::task::spawn_blocking(move || -> anyhow::Result<crate::app::import::Imported> {
                        let candidates = crate::app::import::node_candidates_at(&input, &cwd)?;
                        let selected: Vec<usize> = (0..candidates.tags.len()).collect();
                        let mode = if replace {
                            crate::app::import::MergeMode::Replace
                        } else {
                            crate::app::import::MergeMode::Append
                        };
                        crate::app::import::merge_selected_nodes(&current_text, &candidates, &selected, mode)
                    })
                    .await??;
                    protocol::save_nodes_document(
                        &endpoint,
                        instance.clone(),
                        Some(current_doc.path),
                        Some(current_doc.text),
                        imported.text,
                    )
                    .await
                }
                .await;
                let _ = event_tx.send(BackendEvent::Busy(None)).await;
                match res {
                    Ok(msg) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: true,
                                message: msg,
                            })
                            .await;
                        if let Ok(tags) = protocol::node_tags(&endpoint, instance.clone()).await {
                            let _ = event_tx
                                .send(BackendEvent::NodeTagsLoaded { instance, tags })
                                .await;
                        }
                        let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::SplitInlineNodes { instance } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let _ = event_tx
                    .send(BackendEvent::Busy(Some("Extracting inline nodes...".into())))
                    .await;
                let res = async {
                    let doc = match protocol::query(
                        &endpoint,
                        v2::Query::Document {
                            instance: instance.clone(),
                        },
                    )
                    .await?
                    {
                        ResponseBody::Document(d) => d,
                        other => anyhow::bail!("Unexpected document reply: {other:?}"),
                    };
                    let split = astra_convert::split_nodes_from_core(&doc.text)?;
                    if split.extracted == 0 {
                        return Ok("No inline outbounds to extract".to_owned());
                    }
                    let files = vec![
                        v2::BundleFileWrite {
                            scope: v2::FileScope::Config,
                            path: None,
                            original: Some(doc.text),
                            text: split.core_toml,
                        },
                        v2::BundleFileWrite {
                            scope: v2::FileScope::Nodes,
                            path: None,
                            original: None,
                            text: split.nodes_toml,
                        },
                    ];
                    protocol::save_bundle(&endpoint, instance, files).await
                }
                .await;
                let _ = event_tx.send(BackendEvent::Busy(None)).await;
                match res {
                    Ok(message) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast { ok: true, message })
                            .await;
                        let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::LoadLogSessions { source } => {
            let resolved = resolve_log_source(&source, &state.rows);
            let home_owned = context.home.clone();
            let event_tx = event_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let sessions = tokio::task::spawn_blocking(move || {
                    crate::client::logs::list_sessions(&home_owned, &resolved)
                        .into_iter()
                        .map(|s| LogSessionEntry {
                            id: s.id,
                            started_ms: s.started_ms,
                            size: s.size,
                            current: s.current,
                        })
                        .collect()
                })
                .await
                .unwrap_or_default();
                let _ = event_tx
                    .send(BackendEvent::LogSessionsLoaded { source, sessions })
                    .await;
            }));
        }
        UiCommand::TailLogs {
            source,
            session_id,
            reset,
        } => {
            if reset
                || state.log_source.as_deref() != Some(source.as_str())
                || state.log_session != session_id
            {
                state.log_gen = state.log_gen.wrapping_add(1);
                state.log_source = Some(source);
                state.log_session = session_id;
                state.log_cursor = None;
                state.log_partial.clear();
                state.log_skip_prefix = false;
                spawn_log_poll(&context.home, state, int_tx, true);
            }
        }
        UiCommand::ToggleTuiLog(enabled) => {
            state.tui_log_enabled = enabled;
            if enabled {
                state.tui_gen = state.tui_gen.wrapping_add(1);
                state.tui_cursor = None;
                state.tui_partial.clear();
                state.tui_skip_prefix = false;
                state.log_gen = state.log_gen.wrapping_add(1);
                state.log_source = Some("@tui".into());
                state.log_session = None;
                state.log_cursor = None;
                state.log_partial.clear();
                state.log_skip_prefix = false;
                spawn_log_poll(&context.home, state, int_tx, true);
                spawn_tui_log_poll(&context.home, state, int_tx, true);
            }
        }
        UiCommand::PrepareElevation {
            instance,
            expected_pid,
        } => {
            #[cfg(unix)]
            {
                let endpoint = endpoint.to_owned();
                let event_tx = event_tx.clone();
                state.bg_tasks.push(tokio::spawn(async move {
                    let _ = event_tx
                        .send(BackendEvent::Busy(Some("Preparing TUN elevation...".into())))
                        .await;
                    let res =
                        protocol::prepare_elevation(&endpoint, instance.clone(), expected_pid)
                            .await;
                    let _ = event_tx.send(BackendEvent::Busy(None)).await;
                    match res {
                        Ok(offer) => {
                            let _ = event_tx
                                .send(BackendEvent::ElevationOfferReady(
                                    crate::v2::action::ElevationOffer {
                                        instance,
                                        socket: offer.socket,
                                        ticket: offer.ticket,
                                        binary: offer.binary,
                                        sudo: offer.sudo,
                                    },
                                ))
                                .await;
                        }
                        Err(err) => {
                            let _ = event_tx
                                .send(BackendEvent::Toast {
                                    ok: false,
                                    message: format!("{err:#}"),
                                })
                                .await;
                        }
                    }
                }));
            }
            #[cfg(not(unix))]
            {
                let _ = (instance, expected_pid);
                let _ = event_tx.try_send(BackendEvent::Toast {
                    ok: false,
                    message: "Unix elevation hand-off is not applicable on this platform".into(),
                });
            }
        }
        UiCommand::WaitElevation { instance, ticket } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let _ = event_tx
                    .send(BackendEvent::Busy(Some(
                        "Waiting for elevated core...".into(),
                    )))
                    .await;
                let res = protocol::wait_elevation(&endpoint, instance, ticket).await;
                let _ = event_tx.send(BackendEvent::Busy(None)).await;
                match res {
                    Ok(_) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: true,
                                message: "TUN enabled by elevated core".into(),
                            })
                            .await;
                        let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::CancelElevation { instance, ticket } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
                if let Err(err) = protocol::cancel_elevation(&endpoint, instance, ticket).await {
                    let _ = event_tx
                        .send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        })
                        .await;
                }
            });
        }
        UiCommand::CopyToClipboard { label, text } => {
            let event_tx = event_tx.clone();
            state.bg_tasks.push(tokio::spawn(async move {
                let res = tokio::task::spawn_blocking(move || {
                    astra_platform::client_os::clipboard::copy(&text)
                })
                .await;
                match res {
                    Ok(Ok(())) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: true,
                                message: format!("Copied {label}"),
                            })
                            .await;
                    }
                    Ok(Err(err)) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err:#}"),
                            })
                            .await;
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err}"),
                            })
                            .await;
                    }
                }
            }));
        }
        UiCommand::LoadSystemInfo => {
            let endpoint = endpoint.to_owned();
            let ctx = context.clone();
            let event_tx = event_tx.clone();
            let started_epoch = state.pref_epoch.load(Ordering::Acquire);
            let pref_epoch = Arc::clone(&state.pref_epoch);
            let save_active = state
                .pref_save_task
                .as_ref()
                .is_some_and(|h| !h.is_finished())
                || state.pending_pref_save.is_some();
            state.sys_info_task.replace(tokio::spawn(async move {
                let local_res = tokio::task::spawn_blocking(move || {
                    let (pref_path, preferences, pref_error) = load_ui_preferences_sync(&ctx);
                    let terminals = crate::client::terminals::discover();
                    let local_info = astra_platform::program_info::ProgramInfo::collect(
                        astra_platform::build_info!(),
                        vec![],
                    );
                    (pref_path, preferences, pref_error, terminals, local_info)
                })
                .await;

                let (terminals, local_info, local_err) = match local_res {
                    Ok((pref_path, preferences, pref_error, terminals, local_info)) => {
                        if !save_active && pref_epoch.load(Ordering::Acquire) == started_epoch {
                            let _ = event_tx
                                .send(BackendEvent::PreferencesLoaded {
                                    path: pref_path,
                                    preferences,
                                    error: pref_error,
                                })
                                .await;
                        }
                        (terminals, Some(local_info), None)
                    }
                    Err(err) => (Vec::new(), None, Some(format!("Local info: {err}"))),
                };

                let (paths_res, mgr_res) = tokio::join!(
                    tokio::time::timeout(Duration::from_secs(3), protocol::storage_paths(&endpoint)),
                    tokio::time::timeout(
                        Duration::from_secs(3),
                        protocol::query(&endpoint, v2::Query::ProgramInfo)
                    )
                );

                let mut errors: Vec<String> = Vec::new();
                if let Some(err) = local_err {
                    errors.push(err);
                }
                let storage_paths = match paths_res {
                    Ok(Ok(paths)) => Some(paths),
                    Ok(Err(err)) => {
                        errors.push(format!("StoragePaths: {err:#}"));
                        None
                    }
                    Err(_) => {
                        errors.push("StoragePaths: timed out".into());
                        None
                    }
                };
                let manager_info = match mgr_res {
                    Ok(Ok(ResponseBody::ProgramInfo(info))) => Some(info),
                    Ok(Ok(other)) => {
                        errors.push(format!("ProgramInfo: unexpected {other:?}"));
                        None
                    }
                    Ok(Err(err)) => {
                        errors.push(format!("ProgramInfo: {err:#}"));
                        None
                    }
                    Err(_) => {
                        errors.push("ProgramInfo: timed out".into());
                        None
                    }
                };

                let error = if errors.is_empty() {
                    None
                } else {
                    Some(errors.join(" · "))
                };
                let _ = event_tx
                    .send(BackendEvent::SystemInfoLoaded(Box::new(SystemInfoSnapshot {
                        storage_paths,
                        manager_info,
                        local_info,
                        terminals,
                        error,
                    })))
                    .await;
            }));
        }
        UiCommand::SaveUiPreferences { language, terminal } => {
            state.pref_epoch.fetch_add(1, Ordering::AcqRel);
            enqueue_pref_save(context, state, event_tx, int_tx, language, terminal);
        }
    }
}

fn pref_file_path(home: &Path) -> PathBuf {
    crate::client::protocol::session_home(home)
        .unwrap_or_else(|_| home.to_path_buf())
        .join(crate::client::preferences::FILE)
}

async fn save_preferences_once(
    context: &crate::windows::Context,
    language: crate::client::preferences::LanguageChoice,
    terminal: String,
    event_tx: &mpsc::Sender<BackendEvent>,
) {
    let ctx = context.clone();
    let pref_path = pref_file_path(&context.home);
    let res = tokio::task::spawn_blocking(move || {
        let (path, mut prefs) = save_ui_preferences_sync(&ctx.home, language, terminal)?;
        let mut ignored_err = None;
        populate_startup_enabled(&ctx, &mut prefs, &mut ignored_err);
        Ok::<_, anyhow::Error>((path, prefs))
    })
    .await;
    match res {
        Ok(Ok((path, preferences))) => {
            let _ = event_tx
                .send(BackendEvent::PreferencesLoaded {
                    path,
                    preferences,
                    error: None,
                })
                .await;
            let _ = event_tx
                .send(BackendEvent::Toast {
                    ok: true,
                    message: "Preferences saved".into(),
                })
                .await;
        }
        Ok(Err(err)) => {
            let msg = format!("{err:#}");
            let _ = event_tx
                .send(BackendEvent::PreferencesSaveFailed {
                    path: pref_path,
                    error: msg.clone(),
                })
                .await;
            let _ = event_tx
                .send(BackendEvent::Toast {
                    ok: false,
                    message: format!("Cannot save preferences: {msg}"),
                })
                .await;
        }
        Err(err) => {
            let msg = format!("Save preferences task failed: {err}");
            let _ = event_tx
                .send(BackendEvent::PreferencesSaveFailed {
                    path: pref_path,
                    error: msg.clone(),
                })
                .await;
            let _ = event_tx
                .send(BackendEvent::Toast {
                    ok: false,
                    message: msg,
                })
                .await;
        }
    }
}

fn enqueue_pref_save(
    context: &crate::windows::Context,
    state: &mut ActorState,
    event_tx: &mpsc::Sender<BackendEvent>,
    int_tx: &mpsc::Sender<InternalMsg>,
    language: crate::client::preferences::LanguageChoice,
    terminal: String,
) {
    if state
        .pref_save_task
        .as_ref()
        .is_some_and(|h| !h.is_finished())
    {
        state.pending_pref_save = Some((language, terminal));
        return;
    }
    let ctx = context.clone();
    let event_tx = event_tx.clone();
    let int_tx = int_tx.clone();
    state.pref_save_task = Some(tokio::spawn(async move {
        save_preferences_once(&ctx, language, terminal, &event_tx).await;
        let _ = int_tx.send(InternalMsg::PrefSaveFinished).await;
    }));
}

async fn drain_pref_save(
    context: &crate::windows::Context,
    state: &mut ActorState,
    event_tx: &mpsc::Sender<BackendEvent>,
) {
    state.refresh_task.abort();
    state.diag_task.abort();
    state.log_task.abort();
    state.tui_log_task.abort();
    state.auto_start_task.abort();
    state.sys_info_task.abort();
    for handle in state.bg_tasks.drain(..) {
        handle.abort();
    }
    if let Some(handle) = state.pref_save_task.take() {
        let _ = handle.await;
    }
    while let Some((language, terminal)) = state.pending_pref_save.take() {
        save_preferences_once(context, language, terminal, event_tx).await;
    }
}

fn load_ui_preferences_sync(
    context: &crate::windows::Context,
) -> (PathBuf, crate::client::preferences::Preferences, Option<String>) {
    let pref_path = pref_file_path(&context.home);
    let (mut preferences, mut pref_error) = crate::client::preferences::load(&pref_path);
    populate_startup_enabled(context, &mut preferences, &mut pref_error);
    (pref_path, preferences, pref_error)
}

fn populate_startup_enabled(
    context: &crate::windows::Context,
    preferences: &mut crate::client::preferences::Preferences,
    pref_error: &mut Option<String>,
) {
    #[cfg(windows)]
    match crate::client::startup::enabled(context) {
        Ok(enabled) => preferences.startup_enabled = enabled,
        Err(err) if pref_error.is_none() => {
            *pref_error = Some(format!("Cannot read startup registration: {err:#}"));
        }
        Err(_) => {}
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    match crate::client::startup_unix::enabled(context) {
        Ok(enabled) => preferences.startup_enabled = enabled,
        Err(err) if pref_error.is_none() => {
            *pref_error = Some(format!("Cannot read startup registration: {err:#}"));
        }
        Err(_) => {}
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let _ = (context, preferences, pref_error);
}

pub(crate) fn save_ui_preferences_sync(
    home: &Path,
    language: crate::client::preferences::LanguageChoice,
    terminal: String,
) -> anyhow::Result<(PathBuf, crate::client::preferences::Preferences)> {
    let pref_path = pref_file_path(home);
    let (mut prefs, load_err) = crate::client::preferences::load(&pref_path);
    if let Some(err) = load_err {
        anyhow::bail!("{err}");
    }
    prefs.language = language;
    let clean_term: String = terminal
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    prefs.terminal = if clean_term.is_empty() {
        "auto".to_owned()
    } else {
        clean_term
    };
    astra_platform::storage::prepare_parent(&pref_path)?;
    let data = serde_json::to_vec_pretty(&prefs)?;
    astra_platform::storage::atomic_write_default(&pref_path, &data)?;
    Ok((pref_path, prefs))
}

enum DiagSubmitKind {
    Single {
        instance: String,
        request: astra_ipc::management::v2::NetworkDiagnosticsRequest,
    },
    Batch {
        instance: String,
        request: astra_ipc::management::v2::NetworkBatchRequest,
    },
}

fn start_diag_job(
    endpoint: &Path,
    state: &mut ActorState,
    event_tx: &mpsc::Sender<BackendEvent>,
    label: String,
    submit_kind: DiagSubmitKind,
) {
    let op_id = protocol::id();
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let (submit_tx, submit_watch) = watch::channel(None::<Result<(), String>>);
    state.active_diag = Some(ActiveDiagHandle {
        operation_id: op_id.clone(),
        cancel_flag: cancel_flag.clone(),
        submit_watch,
    });
    let _ = event_tx.try_send(BackendEvent::DiagStarted {
        operation_id: op_id.clone(),
        label,
    });

    let endpoint = endpoint.to_owned();
    let event_tx = event_tx.clone();
    state.diag_task.replace(tokio::spawn(async move {
        let client = network_diagnostics::Client::new(&endpoint);
        let submit_res = match submit_kind {
            DiagSubmitKind::Single { instance, request } => {
                client.submit(op_id.clone(), instance, request).await
            }
            DiagSubmitKind::Batch { instance, request } => {
                client.submit_batch(op_id.clone(), instance, request).await
            }
        };
        match submit_res {
            Ok(_) => {
                let _ = submit_tx.send(Some(Ok(())));
            }
            Err(err) => {
                let msg = format!("{err:#}");
                let _ = submit_tx.send(Some(Err(msg.clone())));
                let _ = event_tx
                    .send(BackendEvent::DiagFailed {
                        operation_id: op_id,
                        message: msg,
                    })
                    .await;
                return;
            }
        }

        let mut cursor: Option<String> = None;
        let mut retries: u32 = 0;
        loop {
            if cancel_flag.load(Ordering::Acquire) {
                break;
            }
            match drain_report_pages(&client, &op_id, &mut cursor, &event_tx, &cancel_flag).await {
                Ok(true) => break,
                Ok(false) => {
                    retries = 0;
                    tokio::time::sleep(DIAG_POLL_INTERVAL).await;
                }
                Err(err) => {
                    if cancel_flag.load(Ordering::Acquire) {
                        break;
                    }
                    retries += 1;
                    if retries >= MAX_DIAG_POLL_RETRIES {
                        let _ = event_tx
                            .send(BackendEvent::DiagFailed {
                                operation_id: op_id,
                                message: format!(
                                    "Diagnostic report failed after {retries} retries: {err:#}"
                                ),
                            })
                            .await;
                        break;
                    }
                    tokio::time::sleep(DIAG_POLL_INTERVAL).await;
                }
            }
        }
    }));
}

async fn drain_report_pages(
    client: &network_diagnostics::Client,
    op_id: &str,
    cursor: &mut Option<String>,
    event_tx: &mpsc::Sender<BackendEvent>,
    cancel_flag: &AtomicBool,
) -> anyhow::Result<bool> {
    loop {
        if cancel_flag.load(Ordering::Acquire) {
            return Ok(true);
        }
        let report: NetworkReport = client.report(op_id, cursor.clone()).await?;
        *cursor = Some(report.cursor.clone());
        let done = report.state.terminal() && !report.has_more;
        let has_more = report.has_more;
        let _ = event_tx
            .send(BackendEvent::DiagReportUpdated(Box::new(report)))
            .await;
        if done {
            return Ok(true);
        }
        if !has_more {
            return Ok(false);
        }
    }
}

fn spawn_manager_op(
    endpoint: &Path,
    event_tx: &mpsc::Sender<BackendEvent>,
    int_tx: &mpsc::Sender<InternalMsg>,
    activity_log: &Option<Arc<tui_log::Log>>,
    busy: String,
    command: v2::Command,
) {
    let endpoint = endpoint.to_owned();
    let event_tx = event_tx.clone();
    let int_tx = int_tx.clone();
    let activity_log = activity_log.clone();
    tokio::spawn(async move {
        if let Some(log) = &activity_log {
            log.write("op", &busy);
        }
        let _ = event_tx.send(BackendEvent::Busy(Some(busy))).await;
        let res = protocol::execute(&endpoint, command).await;
        let _ = event_tx.send(BackendEvent::Busy(None)).await;
        match res {
            Ok(body) => {
                let msg = protocol::done_message(body).unwrap_or_else(|_| "Done".into());
                let _ = event_tx
                    .send(BackendEvent::Toast {
                        ok: true,
                        message: msg,
                    })
                    .await;
                let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
            }
            Err(err) => {
                let _ = event_tx
                    .send(BackendEvent::Toast {
                        ok: false,
                        message: format!("{err:#}"),
                    })
                    .await;
            }
        }
    });
}

fn spawn_start(
    endpoint: &Path,
    event_tx: &mpsc::Sender<BackendEvent>,
    int_tx: &mpsc::Sender<InternalMsg>,
    activity_log: &Option<Arc<tui_log::Log>>,
    instance: String,
    force: bool,
) {
    let endpoint = endpoint.to_owned();
    let event_tx = event_tx.clone();
    let int_tx = int_tx.clone();
    let activity_log = activity_log.clone();
    tokio::spawn(async move {
        let label = if force {
            format!("Force starting {instance}...")
        } else {
            format!("Starting {instance}...")
        };
        if let Some(log) = &activity_log {
            log.write("start", &label);
        }
        let _ = event_tx.send(BackendEvent::Busy(Some(label))).await;
        let command = if force {
            v2::Command::ForceStart {
                instance: instance.clone(),
            }
        } else {
            v2::Command::Start {
                instance: instance.clone(),
            }
        };
        let res = protocol::execute(&endpoint, command).await;
        let _ = event_tx.send(BackendEvent::Busy(None)).await;
        match res {
            Ok(ResponseBody::StartOutcome(outcome)) => match outcome {
                StartOutcome::Started { message } => {
                    let _ = event_tx
                        .send(BackendEvent::Toast { ok: true, message })
                        .await;
                    let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
                }
                StartOutcome::ConfigRegenerated(doc) => {
                    let _ = event_tx
                        .send(BackendEvent::ConfigRegenerated {
                            instance: instance.clone(),
                            message: format!("{instance}: configuration regenerated"),
                        })
                        .await;
                    let _ = event_tx
                        .send(BackendEvent::CoreDocLoaded {
                            instance,
                            doc: Ok(LoadedDoc {
                                instance: doc.instance,
                                kind: DocKind::Core,
                                path: doc.path,
                                original: doc.text.clone(),
                                text: doc.text,
                                revision: doc.revision,
                                writable: true,
                            }),
                        })
                        .await;
                    let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
                }
                StartOutcome::StaleSession { message } => {
                    let _ = event_tx
                        .send(BackendEvent::StaleSessionPrompt { instance, message })
                        .await;
                }
            },
            Ok(other) => {
                let message = protocol::done_message(other).unwrap_or_else(|_| "Started".into());
                let _ = event_tx
                    .send(BackendEvent::Toast { ok: true, message })
                    .await;
                let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
            }
            Err(err) => {
                let _ = event_tx
                    .send(BackendEvent::Toast {
                        ok: false,
                        message: format!("{err:#}"),
                    })
                    .await;
            }
        }
    });
}

fn spawn_runtime_cmd(
    endpoint: &Path,
    event_tx: &mpsc::Sender<BackendEvent>,
    int_tx: &mpsc::Sender<InternalMsg>,
    instance: String,
    command: RuntimeCmd,
    ok_message: String,
) {
    let endpoint = endpoint.to_owned();
    let event_tx = event_tx.clone();
    let int_tx = int_tx.clone();
    tokio::spawn(async move {
        let res = async {
            let (pid, sock, boot_id) = core_link::resolve_socket(&endpoint, &instance).await?;
            core_link::runtime_cmd(&sock, command, pid, boot_id.as_deref()).await
        }
        .await;
        match res {
            Ok(_) => {
                let _ = event_tx
                    .send(BackendEvent::Toast {
                        ok: true,
                        message: ok_message,
                    })
                    .await;
                let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
            }
            Err(err) => {
                let _ = event_tx
                    .send(BackendEvent::Toast {
                        ok: false,
                        message: format!("{err:#}"),
                    })
                    .await;
            }
        }
    });
}

fn spawn_disconnect(
    endpoint: &Path,
    event_tx: &mpsc::Sender<BackendEvent>,
    int_tx: &mpsc::Sender<InternalMsg>,
    instance: String,
    expected_boot_id: Option<String>,
    id: Option<u64>,
) {
    let endpoint = endpoint.to_owned();
    let event_tx = event_tx.clone();
    let int_tx = int_tx.clone();
    let ok_message = match id {
        Some(cid) => format!("Closed connection #{cid}"),
        None => "Closed all connections".into(),
    };
    tokio::spawn(async move {
        let res = async {
            let (pid, sock, actual_boot_id) =
                core_link::resolve_socket(&endpoint, &instance).await?;
            if let Some(expected) = expected_boot_id.as_deref() {
                anyhow::ensure!(
                    actual_boot_id.as_deref() == Some(expected),
                    "Core restarted (boot ID changed); select connection again"
                );
            }
            core_link::runtime_cmd(&sock, RuntimeCmd::Disconnect(id), pid, actual_boot_id.as_deref())
                .await
        }
        .await;
        match res {
            Ok(_) => {
                let _ = event_tx
                    .send(BackendEvent::Toast {
                        ok: true,
                        message: ok_message,
                    })
                    .await;
                let _ = int_tx.try_send(InternalMsg::TriggerRefresh);
            }
            Err(err) => {
                let _ = event_tx
                    .send(BackendEvent::Toast {
                        ok: false,
                        message: format!("{err:#}"),
                    })
                    .await;
            }
        }
    });
}

fn needs_elevation(msg: &str) -> bool {
    msg.contains("administrator permission")
        || msg.contains("CAP_NET_ADMIN")
        || msg.contains("requires root")
        || msg.contains("RequiresLocalAction")
}

fn resolve_log_source(source: &str, rows: &[protocol::Row]) -> String {
    if let Some(mapped) = tui_log::source_name(source) {
        return mapped.to_owned();
    }
    if rows
        .iter()
        .any(|r| r.instance.name == source && r.instance.kind == CoreKind::Server)
    {
        return format!("server-{source}");
    }
    source.to_owned()
}

enum LogChunkResult {
    Waiting,
    Data {
        bytes: Vec<u8>,
        cursor: LogCursor,
        reset: bool,
        skip_prefix: bool,
    },
}

fn read_log_chunk(
    home: &Path,
    source: &str,
    session: Option<&str>,
    cursor: Option<&LogCursor>,
) -> anyhow::Result<LogChunkResult> {
    let path = match session {
        Some(id) => log_sessions::resolve(home, source, id)
            .ok_or_else(|| anyhow::anyhow!("Log session unavailable"))?,
        None => match log_sessions::current(home, source) {
            Some(path) => path,
            None => return Ok(LogChunkResult::Waiting),
        },
    };
    let parsed_cursor = cursor
        .map(|c| {
            let device = c.device.parse::<u64>()?;
            let inode = c.inode.parse::<u64>()?;
            let offset = c.offset.parse::<u64>()?;
            Ok::<_, anyhow::Error>((device, inode, offset))
        })
        .transpose()?;
    let mut file = match File::open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LogChunkResult::Waiting);
        }
        Err(err) => return Err(err.into()),
    };
    let metadata = file.metadata()?;
    anyhow::ensure!(metadata.is_file(), "Log path is not a regular file");
    let (device, inode) = platform::file_identity_sync(&file)?;
    let len = metadata.len();
    let same_file = parsed_cursor.is_some_and(|(d, i, _)| d == device && i == inode);
    let reset = !same_file || parsed_cursor.is_some_and(|(_, _, o)| o > len);
    let offset = match parsed_cursor {
        Some((_, _, o)) if same_file && o <= len => o,
        Some(_) => 0,
        None => len.saturating_sub(LOG_INITIAL_WINDOW),
    };
    let mut skip_prefix = false;
    if parsed_cursor.is_none() && offset > 0 {
        file.seek(SeekFrom::Start(offset - 1))?;
        let mut prev = [0u8; 1];
        file.read_exact(&mut prev)?;
        skip_prefix = prev[0] != b'\n';
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::with_capacity(LOG_CHUNK_BYTES.min((len.saturating_sub(offset)) as usize));
    let n = (&mut file)
        .take(LOG_CHUNK_BYTES as u64)
        .read_to_end(&mut bytes)?;
    if parsed_cursor.is_some() && bytes.is_empty() && !reset {
        return Ok(LogChunkResult::Waiting);
    }
    let next = LogCursor {
        device: device.to_string(),
        inode: inode.to_string(),
        offset: (offset + n as u64).to_string(),
    };
    Ok(LogChunkResult::Data {
        bytes,
        cursor: next,
        reset,
        skip_prefix,
    })
}

fn decode_lines(bytes: &[u8], partial: &mut Vec<u8>, skip_prefix: &mut bool) -> Vec<String> {
    if bytes.is_empty() {
        return Vec::new();
    }
    partial.extend_from_slice(bytes);
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (idx, &b) in partial.iter().enumerate() {
        if b == b'\n' {
            let line_bytes = &partial[start..idx];
            start = idx + 1;
            if *skip_prefix {
                *skip_prefix = false;
                continue;
            }
            let trimmed = line_bytes.strip_suffix(b"\r").unwrap_or(line_bytes);
            lines.push(String::from_utf8_lossy(trimmed).into_owned());
        }
    }
    if start > 0 {
        partial.drain(..start);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::preferences::LanguageChoice;

    fn temp_home(label: &str) -> PathBuf {
        let unique = format!(
            "astra-backend-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        std::env::temp_dir().join(unique)
    }

    #[test]
    fn save_ui_preferences_sync_refuses_to_overwrite_corrupt_file() {
        let home = temp_home("corrupt-sync");
        let pref_path = pref_file_path(&home);
        astra_platform::storage::prepare_parent(&pref_path).unwrap();
        let corrupt_bytes = b"{ not valid json !!!";
        std::fs::write(&pref_path, corrupt_bytes).unwrap();

        let err = save_ui_preferences_sync(&home, LanguageChoice::English, "wezterm".into())
            .expect_err("corrupt preferences file must not be overwritten");
        assert!(!err.to_string().is_empty());
        assert_eq!(std::fs::read(&pref_path).unwrap(), corrupt_bytes);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn backend_serializes_coalesced_saves_and_flushes_before_shutdown() {
        let home = temp_home("flush-quit");
        let pref_path = pref_file_path(&home);
        let ctx = crate::windows::Context {
            executable: PathBuf::from("astra-tui"),
            home: home.clone(),
            config: home.join("cfg"),
            bin: home.join("bin"),
            language: crate::i18n::Language::Simplified,
        };
        let (cmd_tx, cmd_rx) = mpsc::channel(32);
        let (event_tx, mut event_rx) = mpsc::channel(64);
        let handle = spawn(home.join("missing.sock"), ctx, None, cmd_rx, event_tx);

        // Queue several rapid saves and immediately close cmd_tx (simulating quit).
        cmd_tx
            .send(UiCommand::SaveUiPreferences {
                language: LanguageChoice::English,
                terminal: "wt".into(),
            })
            .await
            .unwrap();
        cmd_tx
            .send(UiCommand::SaveUiPreferences {
                language: LanguageChoice::Traditional,
                terminal: "wezterm".into(),
            })
            .await
            .unwrap();
        drop(cmd_tx);

        handle.await.expect("backend shutdown cleanly");

        let (loaded, err) = crate::client::preferences::load(&pref_path);
        assert!(err.is_none(), "unexpected load err: {err:?}");
        assert_eq!(loaded.language, LanguageChoice::Traditional);
        assert_eq!(loaded.terminal, "wezterm");

        let mut saw_toast = false;
        while let Ok(ev) = event_rx.try_recv() {
            if matches!(ev, BackendEvent::Toast { ok: true, .. }) {
                saw_toast = true;
            }
        }
        assert!(saw_toast);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn backend_emits_preferences_save_failed_for_corrupt_file() {
        let home = temp_home("corrupt-backend");
        let pref_path = pref_file_path(&home);
        astra_platform::storage::prepare_parent(&pref_path).unwrap();
        let corrupt_bytes = b"{ broken: [";
        std::fs::write(&pref_path, corrupt_bytes).unwrap();

        let ctx = crate::windows::Context {
            executable: PathBuf::from("astra-tui"),
            home: home.clone(),
            config: home.join("cfg"),
            bin: home.join("bin"),
            language: crate::i18n::Language::Simplified,
        };
        let (cmd_tx, cmd_rx) = mpsc::channel(32);
        let (event_tx, mut event_rx) = mpsc::channel(64);
        let handle = spawn(home.join("missing.sock"), ctx, None, cmd_rx, event_tx);

        cmd_tx
            .send(UiCommand::SaveUiPreferences {
                language: LanguageChoice::English,
                terminal: "wezterm".into(),
            })
            .await
            .unwrap();
        drop(cmd_tx);

        handle.await.expect("backend shutdown cleanly");

        assert_eq!(std::fs::read(&pref_path).unwrap(), corrupt_bytes);
        let mut saw_failed_event = false;
        let mut saw_error_toast = false;
        while let Ok(ev) = event_rx.try_recv() {
            match ev {
                BackendEvent::PreferencesSaveFailed { path, error } => {
                    assert_eq!(path, pref_path);
                    assert!(!error.is_empty());
                    saw_failed_event = true;
                }
                BackendEvent::Toast { ok: false, .. } => {
                    saw_error_toast = true;
                }
                _ => {}
            }
        }
        assert!(saw_failed_event);
        assert!(saw_error_toast);

        let _ = std::fs::remove_dir_all(&home);
    }
}
