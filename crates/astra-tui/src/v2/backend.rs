//! Async Tokio backend actor driving manager v2 IPC, core control sockets, diagnostics, and log tailing.
use crate::client::{core_link, logs::LogCursor, network_diagnostics, protocol};
use crate::v2::action::{
    BackendEvent, DocKind, ExitProbeResult, LoadedDoc, LogSessionEntry, UiCommand,
};
use astra_ipc::management::v2::{self, ResponseBody, StartOutcome};
use astra_model::{runtime::Command as RuntimeCmd, CoreKind};
use astra_platform::{log_sessions, platform, tui_log};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinHandle};

const REFRESH_INTERVAL: Duration = Duration::from_millis(500);
const LOG_INITIAL_WINDOW: u64 = 256 * 1024;
const LOG_CHUNK_BYTES: usize = 64 * 1024;

enum InternalMsg {
    TriggerRefresh,
    UpdateRows(Vec<protocol::Row>),
    TrackDiagOp {
        operation_id: String,
    },
}

#[derive(Default)]
struct ActorState {
    active_instance: Option<String>,
    rows: Vec<protocol::Row>,
    active_diag_op: Option<String>,
    diag_cursor: Option<String>,
    log_source: Option<String>,
    log_session: Option<String>,
    log_cursor: Option<LogCursor>,
    log_partial: Vec<u8>,
    log_skip_prefix: bool,
    tui_log_enabled: bool,
    tui_cursor: Option<LogCursor>,
    tui_partial: Vec<u8>,
    tui_skip_prefix: bool,
    last_core_error: Option<(String, String)>,
}

pub fn spawn(
    endpoint: PathBuf,
    context: crate::windows::Context,
    initial_instance: Option<String>,
    mut cmd_rx: mpsc::UnboundedReceiver<UiCommand>,
    event_tx: mpsc::UnboundedSender<BackendEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        tui_log::begin_session(&context.home);
        let activity_log = tui_log::Log::frontend(&context.home).ok().map(Arc::new);
        if let Some(log) = &activity_log {
            log.write("tui", "Astra TUI v2 started");
        }

        let (int_tx, mut int_rx) = mpsc::unbounded_channel::<InternalMsg>();
        let mut state = ActorState {
            active_instance: initial_instance,
            ..Default::default()
        };

        let mut refresh_in_flight: Option<JoinHandle<()>> = None;
        let mut ticker = tokio::time::interval(REFRESH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        // Kick an immediate initial refresh.
        trigger_refresh(
            &endpoint,
            &context.home,
            &state,
            &event_tx,
            &int_tx,
            &mut refresh_in_flight,
            true,
        );

        loop {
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
                        &mut refresh_in_flight,
                    );
                }
                msg = int_rx.recv() => {
                    let Some(msg) = msg else { break; };
                    match msg {
                        InternalMsg::TriggerRefresh => {
                            trigger_refresh(
                                &endpoint,
                                &context.home,
                                &state,
                                &event_tx,
                                &int_tx,
                                &mut refresh_in_flight,
                                true,
                            );
                        }
                        InternalMsg::UpdateRows(rows) => {
                            state.rows = rows;
                        }
                        InternalMsg::TrackDiagOp { operation_id } => {
                            state.active_diag_op = Some(operation_id);
                            state.diag_cursor = None;
                        }
                    }
                }
                _ = ticker.tick() => {
                    // Refresh instances & active runtime telemetry without piling up requests.
                    trigger_refresh(
                        &endpoint,
                        &context.home,
                        &state,
                        &event_tx,
                        &int_tx,
                        &mut refresh_in_flight,
                        false,
                    );
                    poll_diag_and_logs(&endpoint, &context.home, &mut state, &event_tx).await;
                }
            }
        }
    })
}

fn trigger_refresh(
    endpoint: &Path,
    _home: &Path,
    state: &ActorState,
    event_tx: &mpsc::UnboundedSender<BackendEvent>,
    int_tx: &mpsc::UnboundedSender<InternalMsg>,
    in_flight: &mut Option<JoinHandle<()>>,
    force: bool,
) {
    if !force && in_flight.as_ref().is_some_and(|h| !h.is_finished()) {
        return;
    }
    let endpoint = endpoint.to_owned();
    let preferred = state.active_instance.clone();
    let event_tx = event_tx.clone();
    let int_tx = int_tx.clone();
    let handle = tokio::spawn(async move {
        let Ok(snap) = protocol::instances(&endpoint).await else {
            return;
        };
        let details = snap.details.unwrap_or_default();
        let rows = snap.rows;
        let _ = int_tx.send(InternalMsg::UpdateRows(rows.clone()));
        let target = preferred
            .filter(|name| rows.iter().any(|r| &r.instance.name == name))
            .or_else(|| {
                rows.iter()
                    .find(|r| r.instance.kind == CoreKind::Core && r.pid.is_some())
                    .or_else(|| rows.iter().find(|r| r.pid.is_some()))
                    .or_else(|| rows.first())
                    .map(|r| r.instance.name.clone())
            });

        let _ = event_tx.send(BackendEvent::InstancesUpdated {
            rows: rows.clone(),
            details: details.clone(),
        });

        let Some(name) = target else {
            return;
        };
        let Some(row) = rows.iter().find(|r| r.instance.name == name) else {
            return;
        };
        let detail = details.get(&name);
        if row.pid.is_none() {
            let _ = event_tx.send(BackendEvent::CoreOffline {
                instance: name,
                reason: None,
            });
            return;
        }
        if row.instance.kind == CoreKind::Core {
            if let Some(sock) = detail.and_then(|d| d.control_socket.as_deref()) {
                let boot_id = detail.and_then(|d| d.boot_id.as_deref());
                match core_link::runtime_view(sock, row.pid, boot_id).await {
                    Ok(view) => {
                        let _ = event_tx.send(BackendEvent::RuntimeUpdated {
                            instance: name,
                            view: Box::new(view),
                        });
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::CoreOffline {
                            instance: name,
                            reason: Some(format!("{err:#}")),
                        });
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
                let _ = event_tx.send(BackendEvent::MonitorUpdated {
                    instance: name,
                    snapshot: Box::new(mon),
                });
            }
        }
    });
    *in_flight = Some(handle);
}

async fn poll_diag_and_logs(
    endpoint: &Path,
    home: &Path,
    state: &mut ActorState,
    event_tx: &mpsc::UnboundedSender<BackendEvent>,
) {
    // Poll active network diagnostics job if running.
    if let Some(op_id) = state.active_diag_op.clone() {
        let client = network_diagnostics::Client::new(endpoint);
        let cursor = state.diag_cursor.clone();
        match client.report(&op_id, cursor).await {
            Ok(report) => {
                state.diag_cursor = Some(report.cursor.clone());
                let terminal = report.state.terminal();
                let _ = event_tx.send(BackendEvent::DiagReportUpdated(Box::new(report)));
                if terminal {
                    state.active_diag_op = None;
                    state.diag_cursor = None;
                }
            }
            Err(_) => {
                state.active_diag_op = None;
            }
        }
    }

    // Tail active log source.
    if let Some(source) = state.log_source.clone() {
        let resolved = resolve_log_source(&source, &state.rows);
        let home_owned = home.to_owned();
        let session = state.log_session.clone();
        let cursor = state.log_cursor.clone();
        if let Ok(Ok(chunk)) = tokio::task::spawn_blocking(move || {
            read_log_chunk(&home_owned, &resolved, session.as_deref(), cursor.as_ref())
        })
        .await
        {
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
                    let _ = event_tx.send(BackendEvent::LogsAppended {
                        source,
                        lines,
                        reset,
                    });
                }
            }
        }
    }

    // Tail TUI activity log if enabled.
    if state.tui_log_enabled {
        let home_owned = home.to_owned();
        let cursor = state.tui_cursor.clone();
        if let Ok(Ok(LogChunkResult::Data {
            bytes,
            cursor: next_cursor,
            reset,
            skip_prefix,
        })) = tokio::task::spawn_blocking(move || {
            read_log_chunk(&home_owned, "tui", None, cursor.as_ref())
        })
        .await
        {
            if reset {
                state.tui_partial.clear();
                state.tui_skip_prefix = skip_prefix;
            }
            state.tui_cursor = Some(next_cursor);
            let lines = decode_lines(&bytes, &mut state.tui_partial, &mut state.tui_skip_prefix);
            if !lines.is_empty() {
                let _ = event_tx.send(BackendEvent::TuiLogUpdated { lines });
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_command(
    cmd: UiCommand,
    endpoint: &Path,
    context: &crate::windows::Context,
    state: &mut ActorState,
    event_tx: &mpsc::UnboundedSender<BackendEvent>,
    int_tx: &mpsc::UnboundedSender<InternalMsg>,
    activity_log: &Option<Arc<tui_log::Log>>,
    refresh_in_flight: &mut Option<JoinHandle<()>>,
) {
    // Keep actor's snapshot of rows/details reasonably fresh for socket lookups.
    let _ = &state.last_core_error;

    match cmd {
        UiCommand::Refresh => {
            trigger_refresh(
                endpoint,
                &context.home,
                state,
                event_tx,
                int_tx,
                refresh_in_flight,
                true,
            );
        }
        UiCommand::SelectInstance(inst) => {
            state.active_instance = Some(inst.clone());
            trigger_refresh(
                endpoint,
                &context.home,
                state,
                event_tx,
                int_tx,
                refresh_in_flight,
                true,
            );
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
                let _ = event_tx.send(BackendEvent::Busy(Some(format!(
                    "TUN -> {}",
                    if enabled { "ON" } else { "OFF" }
                ))));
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
                let _ = event_tx.send(BackendEvent::Busy(None));
                match res {
                    Ok(None) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: true,
                            message: format!("TUN {}", if enabled { "enabled" } else { "disabled" }),
                        });
                        let _ = int_tx.send(InternalMsg::TriggerRefresh);
                    }
                    Ok(Some((message, expected_pid))) => {
                        let _ = event_tx.send(BackendEvent::ElevationRequired {
                            instance,
                            message,
                            expected_pid,
                        });
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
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
        UiCommand::Disconnect { instance, id } => {
            let label = match id {
                Some(cid) => format!("Closed connection #{cid}"),
                None => "Closed all connections".into(),
            };
            spawn_runtime_cmd(
                endpoint,
                event_tx,
                int_tx,
                instance,
                RuntimeCmd::Disconnect(id),
                label,
            );
        }
        UiCommand::ExplainRoute { instance, request } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
                let res = async {
                    let (pid, sock, boot_id) = core_link::resolve_socket(&endpoint, &instance).await?;
                    core_link::explain_route(&sock, pid, boot_id.as_deref(), request).await
                }
                .await;
                match res {
                    Ok(exp) => {
                        let _ = event_tx.send(BackendEvent::RouteExplained(Box::new(exp)));
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        UiCommand::FakeIpLookup {
            instance,
            addresses,
        } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
                let addr_strs: Vec<String> = addresses.iter().map(ToString::to_string).collect();
                let res = async {
                    let (_pid, sock, boot_id) = core_link::resolve_socket(&endpoint, &instance).await?;
                    core_link::fake_ip_lookup(&sock, &instance, boot_id.as_deref(), addr_strs).await
                }
                .await;
                match res {
                    Ok(reply) => {
                        let _ = event_tx.send(BackendEvent::FakeIpResolved(Box::new(reply)));
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        UiCommand::SetLogLevel { instance, level } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            tokio::spawn(async move {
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
                        let _ = event_tx.send(BackendEvent::LogLevelUpdated { instance, level });
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: true,
                            message: msg,
                        });
                        let _ = int_tx.send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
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
            tokio::spawn(async move {
                let _ = event_tx.send(BackendEvent::Busy(Some(format!("Probing {outbound}..."))));
                let res = protocol::exit_probe(
                    &endpoint,
                    instance.clone(),
                    outbound.clone(),
                    ip,
                    Some(Duration::from_secs(60)),
                )
                .await;
                let _ = event_tx.send(BackendEvent::Busy(None));
                match res {
                    Ok(probe) => {
                        let _ = event_tx.send(BackendEvent::ExitProbeFinished(ExitProbeResult {
                            instance,
                            outbound: probe.outbound,
                            connect_ms: probe.connect_ms,
                            elapsed_ms: probe.elapsed_ms,
                            ip: probe.ip.map(|addr| addr.to_string()),
                            error: probe.error,
                        }));
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::ExitProbeFinished(ExitProbeResult {
                            instance,
                            outbound,
                            connect_ms: None,
                            elapsed_ms: 0,
                            ip: None,
                            error: Some(format!("{err:#}")),
                        }));
                    }
                }
            });
        }
        UiCommand::GroupDiagnostics { instance, targets } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
                let _ = event_tx.send(BackendEvent::Busy(Some(format!(
                    "Running diagnostics ({instance})..."
                ))));
                let res = protocol::execute(
                    &endpoint,
                    v2::Command::Diagnostics {
                        instance: instance.clone(),
                        targets,
                    },
                )
                .await;
                let _ = event_tx.send(BackendEvent::Busy(None));
                match res {
                    Ok(ResponseBody::Diagnostics(val)) => {
                        match serde_json::from_value::<astra_model::diagnostics::Report>(val) {
                            Ok(report) => {
                                let count = report.probes.len();
                                let _ = event_tx.send(BackendEvent::GroupDiagnosticsFinished {
                                    instance,
                                    report: Box::new(report),
                                });
                                let _ = event_tx.send(BackendEvent::Toast {
                                    ok: true,
                                    message: format!("Diagnostics complete ({count} probes)"),
                                });
                            }
                            Err(err) => {
                                let _ = event_tx.send(BackendEvent::Toast {
                                    ok: false,
                                    message: format!("Decode diagnostics: {err}"),
                                });
                            }
                        }
                    }
                    Ok(other) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("Unexpected diagnostics reply: {other:?}"),
                        });
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        UiCommand::NetworkDiagnostics { instance, request } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            let label = format!("{}", request.probe);
            tokio::spawn(async move {
                let op_id = protocol::id();
                let client = network_diagnostics::Client::new(&endpoint);
                match client.submit(op_id.clone(), instance, request).await {
                    Ok(task) => {
                        let _ = int_tx.send(InternalMsg::TrackDiagOp {
                            operation_id: task.id.clone(),
                        });
                        let _ = event_tx.send(BackendEvent::DiagStarted {
                            operation_id: task.id,
                            label,
                        });
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        UiCommand::NetworkDiagnosticsBatch { instance, request } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            tokio::spawn(async move {
                let op_id = protocol::id();
                let client = network_diagnostics::Client::new(&endpoint);
                let count = request.projects.len();
                match client.submit_batch(op_id.clone(), instance, request).await {
                    Ok(task) => {
                        let _ = int_tx.send(InternalMsg::TrackDiagOp {
                            operation_id: task.id.clone(),
                        });
                        let _ = event_tx.send(BackendEvent::DiagStarted {
                            operation_id: task.id,
                            label: format!("Batch diagnostics ({count})"),
                        });
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        UiCommand::CancelTask { operation_id } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
                let client = network_diagnostics::Client::new(&endpoint);
                let cancel_id = protocol::id();
                match client.cancel(&operation_id, cancel_id).await {
                    Ok(report) => {
                        let _ = event_tx.send(BackendEvent::DiagReportUpdated(Box::new(report)));
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: true,
                            message: "Diagnostic task cancelled".into(),
                        });
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        UiCommand::QueryNetworkState => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
                match protocol::query(&endpoint, v2::Query::NetworkState).await {
                    Ok(ResponseBody::NetworkState(snapshot)) => {
                        let _ = event_tx.send(BackendEvent::NetworkStateUpdated(Box::new(snapshot)));
                    }
                    Ok(_) => {}
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        UiCommand::FetchMonitor { instance } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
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
                        let _ = event_tx.send(BackendEvent::MonitorUpdated {
                            instance,
                            snapshot: Box::new(mon),
                        });
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        UiCommand::LoadCoreDoc { instance } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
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
                let _ = event_tx.send(BackendEvent::CoreDocLoaded { instance, doc: res });
            });
        }
        UiCommand::LoadRoutingDoc { instance } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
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
                let _ = event_tx.send(BackendEvent::RoutingDocLoaded { instance, doc: res });
            });
        }
        UiCommand::LoadNodeSources { instance } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
                let res = protocol::node_sources(&endpoint, instance.clone())
                    .await
                    .map_err(|e| format!("{e:#}"));
                let _ = event_tx.send(BackendEvent::NodeSourcesLoaded {
                    instance,
                    sources: res,
                });
            });
        }
        UiCommand::LoadNodesDoc { instance, path } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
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
                let _ = event_tx.send(BackendEvent::NodesDocLoaded { instance, doc: res });
            });
        }
        UiCommand::LoadNodeTags { instance } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
                if let Ok(tags) = protocol::node_tags(&endpoint, instance.clone()).await {
                    let _ = event_tx.send(BackendEvent::NodeTagsLoaded { instance, tags });
                }
            });
        }
        UiCommand::LoadSubscriptionNodes { instance } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
                if let Ok(nodes) = protocol::subscription_nodes(&endpoint, instance.clone()).await {
                    let _ = event_tx.send(BackendEvent::SubscriptionNodesLoaded { instance, nodes });
                }
            });
        }
        UiCommand::SaveConfig {
            instance,
            original,
            text,
        } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            tokio::spawn(async move {
                let _ = event_tx.send(BackendEvent::Busy(Some(format!("Saving {instance}..."))));
                let res = protocol::save_document(&endpoint, instance.clone(), original, text).await;
                let _ = event_tx.send(BackendEvent::Busy(None));
                match res {
                    Ok(message) => {
                        let _ = event_tx.send(BackendEvent::SaveCompleted {
                            instance: instance.clone(),
                            kind: DocKind::Core,
                            ok: true,
                            message,
                        });
                        if let Ok(ResponseBody::Document(doc)) = protocol::query(
                            &endpoint,
                            v2::Query::Document {
                                instance: instance.clone(),
                            },
                        )
                        .await
                        {
                            let _ = event_tx.send(BackendEvent::CoreDocLoaded {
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
                            });
                        }
                        let _ = int_tx.send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::SaveCompleted {
                            instance,
                            kind: DocKind::Core,
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        UiCommand::SaveRouting {
            instance,
            original,
            text,
        } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            tokio::spawn(async move {
                let _ = event_tx.send(BackendEvent::Busy(Some(format!(
                    "Saving routing ({instance})..."
                ))));
                let res =
                    protocol::save_routing_document(&endpoint, instance.clone(), original, text)
                        .await;
                let _ = event_tx.send(BackendEvent::Busy(None));
                match res {
                    Ok(message) => {
                        let _ = event_tx.send(BackendEvent::SaveCompleted {
                            instance: instance.clone(),
                            kind: DocKind::Routing,
                            ok: true,
                            message,
                        });
                        if let Ok(ResponseBody::Document(doc)) = protocol::query(
                            &endpoint,
                            v2::Query::RoutingDocument {
                                instance: instance.clone(),
                            },
                        )
                        .await
                        {
                            let _ = event_tx.send(BackendEvent::RoutingDocLoaded {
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
                            });
                        }
                        let _ = int_tx.send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::SaveCompleted {
                            instance,
                            kind: DocKind::Routing,
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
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
            tokio::spawn(async move {
                let _ = event_tx.send(BackendEvent::Busy(Some(format!(
                    "Saving nodes ({instance})..."
                ))));
                let res = protocol::save_nodes_document(
                    &endpoint,
                    instance.clone(),
                    path.clone(),
                    original,
                    text,
                )
                .await;
                let _ = event_tx.send(BackendEvent::Busy(None));
                match res {
                    Ok(message) => {
                        let _ = event_tx.send(BackendEvent::SaveCompleted {
                            instance: instance.clone(),
                            kind: DocKind::Nodes(path.clone()),
                            ok: true,
                            message,
                        });
                        if let Ok(doc) =
                            protocol::nodes_document(&endpoint, instance.clone(), path).await
                        {
                            let _ = event_tx.send(BackendEvent::NodesDocLoaded {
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
                            });
                        }
                        if let Ok(tags) = protocol::node_tags(&endpoint, instance.clone()).await {
                            let _ = event_tx.send(BackendEvent::NodeTagsLoaded { instance, tags });
                        }
                        let _ = int_tx.send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::SaveCompleted {
                            instance,
                            kind: DocKind::Nodes(path),
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        UiCommand::SaveBundle { instance, files } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            tokio::spawn(async move {
                let _ = event_tx.send(BackendEvent::Busy(Some(format!(
                    "Saving bundle ({instance})..."
                ))));
                let res = protocol::save_bundle(&endpoint, instance.clone(), files).await;
                let _ = event_tx.send(BackendEvent::Busy(None));
                match res {
                    Ok(message) => {
                        let _ = event_tx.send(BackendEvent::SaveCompleted {
                            instance,
                            kind: DocKind::Core,
                            ok: true,
                            message,
                        });
                        let _ = int_tx.send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::SaveCompleted {
                            instance,
                            kind: DocKind::Core,
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        UiCommand::ImportConfig { instance, input } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            tokio::spawn(async move {
                let _ = event_tx.send(BackendEvent::Busy(Some("Importing configuration...".into())));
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
                let _ = event_tx.send(BackendEvent::Busy(None));
                match res {
                    Ok((msg, warnings)) => {
                        let suffix = if warnings.is_empty() {
                            String::new()
                        } else {
                            format!(" ({} warnings)", warnings.len())
                        };
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: true,
                            message: format!("{msg}{suffix}"),
                        });
                        let _ = int_tx.send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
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
            tokio::spawn(async move {
                let _ = event_tx.send(BackendEvent::Busy(Some("Importing nodes...".into())));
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
                let _ = event_tx.send(BackendEvent::Busy(None));
                match res {
                    Ok(msg) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: true,
                            message: msg,
                        });
                        if let Ok(tags) = protocol::node_tags(&endpoint, instance.clone()).await {
                            let _ = event_tx.send(BackendEvent::NodeTagsLoaded { instance, tags });
                        }
                        let _ = int_tx.send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        UiCommand::SplitInlineNodes { instance } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            tokio::spawn(async move {
                let _ = event_tx.send(BackendEvent::Busy(Some("Extracting inline nodes...".into())));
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
                let _ = event_tx.send(BackendEvent::Busy(None));
                match res {
                    Ok(message) => {
                        let _ = event_tx.send(BackendEvent::Toast { ok: true, message });
                        let _ = int_tx.send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        UiCommand::LoadLogSessions { source } => {
            let resolved = resolve_log_source(&source, &state.rows);
            let home_owned = context.home.clone();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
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
                let _ = event_tx.send(BackendEvent::LogSessionsLoaded { source, sessions });
            });
        }
        UiCommand::TailLogs {
            source,
            session_id,
            reset,
        } => {
            if reset || state.log_source.as_deref() != Some(source.as_str()) || state.log_session != session_id {
                state.log_source = Some(source);
                state.log_session = session_id;
                state.log_cursor = None;
                state.log_partial.clear();
                state.log_skip_prefix = false;
            }
        }
        UiCommand::ToggleTuiLog(enabled) => {
            state.tui_log_enabled = enabled;
            if enabled {
                state.tui_cursor = None;
                state.tui_partial.clear();
                state.tui_skip_prefix = false;
                state.log_source = Some("@tui".into());
                state.log_session = None;
                state.log_cursor = None;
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
                tokio::spawn(async move {
                    let _ = event_tx.send(BackendEvent::Busy(Some("Preparing TUN elevation...".into())));
                    let res = protocol::prepare_elevation(&endpoint, instance.clone(), expected_pid).await;
                    let _ = event_tx.send(BackendEvent::Busy(None));
                    match res {
                        Ok(offer) => {
                            let _ = event_tx.send(BackendEvent::ElevationOfferReady(
                                crate::v2::action::ElevationOffer {
                                    instance,
                                    socket: offer.socket,
                                    ticket: offer.ticket,
                                    binary: offer.binary,
                                    sudo: offer.sudo,
                                },
                            ));
                        }
                        Err(err) => {
                            let _ = event_tx.send(BackendEvent::Toast {
                                ok: false,
                                message: format!("{err:#}"),
                            });
                        }
                    }
                });
            }
            #[cfg(not(unix))]
            {
                let _ = (instance, expected_pid);
                let _ = event_tx.send(BackendEvent::Toast {
                    ok: false,
                    message: "Unix elevation hand-off is not applicable on this platform".into(),
                });
            }
        }
        UiCommand::WaitElevation { instance, ticket } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            let int_tx = int_tx.clone();
            tokio::spawn(async move {
                let _ = event_tx.send(BackendEvent::Busy(Some("Waiting for elevated core...".into())));
                let res = protocol::wait_elevation(&endpoint, instance, ticket).await;
                let _ = event_tx.send(BackendEvent::Busy(None));
                match res {
                    Ok(_) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: true,
                            message: "TUN enabled by elevated core".into(),
                        });
                        let _ = int_tx.send(InternalMsg::TriggerRefresh);
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                }
            });
        }
        UiCommand::CancelElevation { instance, ticket } => {
            let endpoint = endpoint.to_owned();
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
                if let Err(err) = protocol::cancel_elevation(&endpoint, instance, ticket).await {
                    let _ = event_tx.send(BackendEvent::Toast {
                        ok: false,
                        message: format!("{err:#}"),
                    });
                }
            });
        }
        UiCommand::CopyToClipboard { label, text } => {
            let event_tx = event_tx.clone();
            tokio::spawn(async move {
                let res = tokio::task::spawn_blocking(move || {
                    astra_platform::client_os::clipboard::copy(&text)
                })
                .await;
                match res {
                    Ok(Ok(())) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: true,
                            message: format!("Copied {label}"),
                        });
                    }
                    Ok(Err(err)) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err:#}"),
                        });
                    }
                    Err(err) => {
                        let _ = event_tx.send(BackendEvent::Toast {
                            ok: false,
                            message: format!("{err}"),
                        });
                    }
                }
            });
        }
    }
}

fn spawn_manager_op(
    endpoint: &Path,
    event_tx: &mpsc::UnboundedSender<BackendEvent>,
    int_tx: &mpsc::UnboundedSender<InternalMsg>,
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
        let _ = event_tx.send(BackendEvent::Busy(Some(busy)));
        let res = protocol::execute(&endpoint, command).await;
        let _ = event_tx.send(BackendEvent::Busy(None));
        match res {
            Ok(body) => {
                let msg = protocol::done_message(body).unwrap_or_else(|_| "Done".into());
                let _ = event_tx.send(BackendEvent::Toast {
                    ok: true,
                    message: msg,
                });
                let _ = int_tx.send(InternalMsg::TriggerRefresh);
            }
            Err(err) => {
                let _ = event_tx.send(BackendEvent::Toast {
                    ok: false,
                    message: format!("{err:#}"),
                });
            }
        }
    });
}

fn spawn_start(
    endpoint: &Path,
    event_tx: &mpsc::UnboundedSender<BackendEvent>,
    int_tx: &mpsc::UnboundedSender<InternalMsg>,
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
        let _ = event_tx.send(BackendEvent::Busy(Some(label)));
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
        let _ = event_tx.send(BackendEvent::Busy(None));
        match res {
            Ok(ResponseBody::StartOutcome(outcome)) => match outcome {
                StartOutcome::Started { message } => {
                    let _ = event_tx.send(BackendEvent::Toast { ok: true, message });
                    let _ = int_tx.send(InternalMsg::TriggerRefresh);
                }
                StartOutcome::ConfigRegenerated(doc) => {
                    let _ = event_tx.send(BackendEvent::ConfigRegenerated {
                        instance: instance.clone(),
                        message: format!("{instance}: configuration regenerated"),
                    });
                    let _ = event_tx.send(BackendEvent::CoreDocLoaded {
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
                    });
                    let _ = int_tx.send(InternalMsg::TriggerRefresh);
                }
                StartOutcome::StaleSession { message } => {
                    let _ = event_tx.send(BackendEvent::StaleSessionPrompt { instance, message });
                }
            },
            Ok(other) => {
                let message = protocol::done_message(other).unwrap_or_else(|_| "Started".into());
                let _ = event_tx.send(BackendEvent::Toast { ok: true, message });
                let _ = int_tx.send(InternalMsg::TriggerRefresh);
            }
            Err(err) => {
                let _ = event_tx.send(BackendEvent::Toast {
                    ok: false,
                    message: format!("{err:#}"),
                });
            }
        }
    });
}

fn spawn_runtime_cmd(
    endpoint: &Path,
    event_tx: &mpsc::UnboundedSender<BackendEvent>,
    int_tx: &mpsc::UnboundedSender<InternalMsg>,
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
                let _ = event_tx.send(BackendEvent::Toast {
                    ok: true,
                    message: ok_message,
                });
                let _ = int_tx.send(InternalMsg::TriggerRefresh);
            }
            Err(err) => {
                let _ = event_tx.send(BackendEvent::Toast {
                    ok: false,
                    message: format!("{err:#}"),
                });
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
