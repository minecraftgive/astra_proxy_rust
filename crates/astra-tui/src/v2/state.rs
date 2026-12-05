//! Central reactive state for Astra TUI v2, cleanly decoupled from per-workspace state structs.
use crate::client::core_link::FakeIpLookupReply;
use crate::client::protocol::{InstanceDetails, Row};
use crate::v2::{
    action::{
        BackendEvent, ElevationOffer, ExitProbeResult, LoadedDoc, LogSessionEntry, UiCommand,
        WorkspaceTab,
    },
    i18n::{tr, Lang},
    modals::{ConfirmAction, ModalState, PromptTarget, TextEditorModal},
    theme::Theme,
    ws_control, ws_logs, ws_profiles, ws_routing, ws_traffic,
};
use astra_ipc::management::v2::{MonitorSnapshot, NetworkReport, NodeSourceInfo};
use astra_model::{
    control::RouteExplanation,
    diagnostics::Report as GroupDiagnosticsReport,
    logging::LogLevel,
    network_state::Snapshot as NetworkStateSnapshot,
    runtime::{RuntimeTelemetry, RuntimeView, Snapshot},
    CoreKind, SubscriptionNodes,
};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    path::PathBuf,
    time::Instant,
};
use tokio::sync::mpsc;

const THROUGHPUT_HISTORY_CAP: usize = 120;
const LOG_BUFFER_CAP: usize = 5000;
const TOAST_TTL_TICKS: u64 = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToastState {
    pub ok: bool,
    pub message: String,
    pub expires_at_tick: u64,
}

pub struct AppState {
    pub endpoint: PathBuf,
    pub context: crate::windows::Context,
    pub tab: WorkspaceTab,
    pub lang: Lang,
    pub theme: Theme,
    pub cmd_tx: mpsc::UnboundedSender<UiCommand>,

    pub instances: Vec<Row>,
    pub instance_details: HashMap<String, InstanceDetails>,
    pub active_instance: Option<String>,
    pub runtime: Option<RuntimeView>,
    pub core_online: bool,
    pub core_error: Option<String>,

    pub up_history: VecDeque<u64>,
    pub down_history: VecDeque<u64>,
    pub prev_upload_bytes: Option<u64>,
    pub prev_download_bytes: Option<u64>,
    pub up_bps: u64,
    pub down_bps: u64,
    pub prev_proxy_upload_bytes: Option<u64>,
    pub prev_proxy_download_bytes: Option<u64>,
    pub proxy_up_bps: u64,
    pub proxy_down_bps: u64,
    pub last_sample_instant: Option<Instant>,

    pub last_exit_probe: Option<ExitProbeResult>,
    pub last_route_explanation: Option<RouteExplanation>,
    pub last_fake_ip: Option<FakeIpLookupReply>,
    pub last_group_diagnostics: Option<GroupDiagnosticsReport>,
    pub monitor_snapshot: Option<MonitorSnapshot>,
    pub network_state: Option<NetworkStateSnapshot>,

    pub routing_doc: Option<LoadedDoc>,
    pub routing_doc_error: Option<String>,
    pub routing_doc_seq: u64,
    pub loaded_doc: Option<LoadedDoc>,
    pub loaded_doc_seq: u64,
    pub node_sources: Vec<NodeSourceInfo>,
    pub node_tags: Vec<String>,
    pub subscription_nodes: BTreeMap<String, SubscriptionNodes>,

    pub active_diag_op: Option<String>,
    pub diag_report: Option<NetworkReport>,

    pub log_source: Option<String>,
    pub log_sessions: Vec<LogSessionEntry>,
    pub log_lines: VecDeque<String>,
    pub log_level: LogLevel,
    pub tui_log_lines: Vec<String>,
    pub tui_log_enabled: bool,

    pub toast: Option<ToastState>,
    pub busy_label: Option<String>,
    pub tick: u64,
    pub modal: Option<ModalState>,
    pub last_prompt_value: Option<(WorkspaceTab, String, String)>,
    pub pending_elevation_handoff: Option<ElevationOffer>,
    pub should_quit: bool,
    pub mouse_enabled: bool,

    // Per-workspace isolated state structs owned by Wave 2 workers.
    pub control: ws_control::State,
    pub traffic: ws_traffic::State,
    pub routing: ws_routing::State,
    pub profiles: ws_profiles::State,
    pub logs: ws_logs::State,
}

impl AppState {
    pub fn new(
        endpoint: PathBuf,
        context: crate::windows::Context,
        launch: crate::windows::Launch,
        cmd_tx: mpsc::UnboundedSender<UiCommand>,
    ) -> Self {
        let lang = Lang::from_app(context.language);
        let tab = launch
            .view
            .map(WorkspaceTab::from_launch_view)
            .unwrap_or(WorkspaceTab::Control);
        let tui_log_enabled = launch.view == Some(crate::windows::View::TuiLog);
        let mut traffic = ws_traffic::State::default();
        if launch.view == Some(crate::windows::View::Dns) {
            traffic.sub_tab = 1;
        }
        let mut routing = ws_routing::State::default();
        if launch.view == Some(crate::windows::View::Diagnostics) {
            routing.sub_view = ws_routing::SubView::Diagnostics;
        }
        let mut profiles = ws_profiles::State::default();
        if launch.view == Some(crate::windows::View::Nodes) {
            profiles.doc_target = ws_profiles::DocTarget::Nodes;
        }
        Self {
            endpoint,
            context,
            tab,
            lang,
            theme: Theme::from_env(),
            cmd_tx,
            instances: Vec::new(),
            instance_details: HashMap::new(),
            active_instance: launch.instance,
            runtime: None,
            core_online: false,
            core_error: None,
            up_history: VecDeque::with_capacity(THROUGHPUT_HISTORY_CAP),
            down_history: VecDeque::with_capacity(THROUGHPUT_HISTORY_CAP),
            prev_upload_bytes: None,
            prev_download_bytes: None,
            up_bps: 0,
            down_bps: 0,
            prev_proxy_upload_bytes: None,
            prev_proxy_download_bytes: None,
            proxy_up_bps: 0,
            proxy_down_bps: 0,
            last_sample_instant: None,
            last_exit_probe: None,
            last_route_explanation: None,
            last_fake_ip: None,
            last_group_diagnostics: None,
            monitor_snapshot: None,
            network_state: None,
            routing_doc: None,
            routing_doc_error: None,
            routing_doc_seq: 0,
            loaded_doc: None,
            loaded_doc_seq: 0,
            node_sources: Vec::new(),
            node_tags: Vec::new(),
            subscription_nodes: BTreeMap::new(),
            active_diag_op: None,
            diag_report: None,
            log_source: if tui_log_enabled {
                Some("@tui".into())
            } else {
                None
            },
            log_sessions: Vec::new(),
            log_lines: VecDeque::with_capacity(LOG_BUFFER_CAP),
            log_level: LogLevel::Info,
            tui_log_lines: Vec::new(),
            tui_log_enabled,
            toast: None,
            busy_label: None,
            tick: 0,
            modal: None,
            last_prompt_value: None,
            pending_elevation_handoff: None,
            should_quit: false,
            mouse_enabled: true,
            control: ws_control::State::default(),
            traffic,
            routing,
            profiles,
            logs: ws_logs::State::default(),
        }
    }

    pub fn send(&self, cmd: UiCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn switch_tab(&mut self, tab: WorkspaceTab) {
        self.tab = tab;
        match tab {
            WorkspaceTab::Traffic => {
                if self.network_state.is_none() {
                    self.send(UiCommand::QueryNetworkState);
                }
            }
            WorkspaceTab::Routing => {
                if self.routing.sub_view == ws_routing::SubView::Diagnostics {
                    if self.network_state.is_none() {
                        self.send(UiCommand::QueryNetworkState);
                    }
                    if self.node_tags.is_empty() && self.active_kind() == Some(CoreKind::Core) {
                        if let Some(instance) = self.active_instance_name().map(str::to_owned) {
                            self.send(UiCommand::LoadNodeTags { instance });
                        }
                    }
                }
                if self.routing_doc.is_none() && self.active_kind() == Some(CoreKind::Core) {
                    if let Some(instance) = self.active_instance_name().map(str::to_owned) {
                        self.send(UiCommand::LoadRoutingDoc { instance });
                    }
                }
            }
            WorkspaceTab::Profiles => {
                if let Some(instance) = self.active_instance_name().map(str::to_owned) {
                    if self.loaded_doc.as_ref().is_none_or(|d| d.instance != instance) {
                        self.send(UiCommand::LoadCoreDoc {
                            instance: instance.clone(),
                        });
                    }
                    if self.active_kind() == Some(CoreKind::Core) {
                        self.send(UiCommand::LoadNodeSources {
                            instance: instance.clone(),
                        });
                        self.send(UiCommand::LoadNodeTags { instance });
                    }
                }
            }
            WorkspaceTab::Logs => {
                let source = if self.tui_log_enabled {
                    Some("@tui".to_owned())
                } else {
                    self.active_instance_name().map(str::to_owned)
                };
                if let Some(source) = source {
                    if self.log_source.as_deref() != Some(source.as_str())
                        || self.log_sessions.is_empty()
                    {
                        self.log_source = Some(source.clone());
                        self.send(UiCommand::LoadLogSessions {
                            source: source.clone(),
                        });
                        self.send(UiCommand::TailLogs {
                            source,
                            session_id: None,
                            reset: true,
                        });
                    }
                }
            }
            WorkspaceTab::Control => {}
        }
    }

    pub fn active_instance_name(&self) -> Option<&str> {
        self.active_instance.as_deref()
    }

    pub fn active_instance_ref(&self) -> Option<&Row> {
        let name = self.active_instance.as_deref()?;
        self.instances.iter().find(|r| r.instance.name == name)
    }

    pub fn active_details(&self) -> Option<&InstanceDetails> {
        let name = self.active_instance.as_deref()?;
        self.instance_details.get(name)
    }

    pub fn active_kind(&self) -> Option<CoreKind> {
        self.active_instance_ref().map(|r| r.instance.kind)
    }

    pub fn is_running(&self) -> bool {
        self.active_instance_ref().is_some_and(|r| r.pid.is_some())
    }

    pub fn is_core_running(&self) -> bool {
        self.active_kind() == Some(CoreKind::Core) && self.is_running()
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.runtime.as_ref().map(|rv| &rv.snapshot)
    }

    pub fn telemetry(&self) -> Option<&RuntimeTelemetry> {
        self.runtime.as_ref().and_then(|rv| rv.telemetry.as_ref())
    }

    pub fn set_toast(&mut self, ok: bool, message: impl Into<String>) {
        self.toast = Some(ToastState {
            ok,
            message: message.into(),
            expires_at_tick: self.tick.saturating_add(TOAST_TTL_TICKS),
        });
    }

    pub fn clear_expired_toast(&mut self) {
        if let Some(toast) = &self.toast {
            if self.tick >= toast.expires_at_tick {
                self.toast = None;
            }
        }
    }

    pub fn open_help(&mut self) {
        self.modal = Some(ModalState::Help { scroll: 0 });
    }

    pub fn open_palette(&mut self) {
        self.modal = Some(ModalState::Palette {
            input: crate::kit::TextInput::default(),
            selected: 0,
        });
    }

    pub fn open_confirm(
        &mut self,
        title: impl Into<String>,
        body: impl Into<String>,
        on_confirm: ConfirmAction,
        danger: bool,
    ) {
        self.modal = Some(ModalState::Confirm {
            title: title.into(),
            body: body.into(),
            on_confirm,
            danger,
            focused_confirm: true,
        });
    }

    pub fn open_input_prompt(
        &mut self,
        title: impl Into<String>,
        hint: impl Into<String>,
        initial: impl Into<String>,
        on_submit: PromptTarget,
    ) {
        let initial = initial.into();
        let input = if initial.is_empty() {
            crate::kit::TextInput::default()
        } else {
            crate::kit::TextInput::new(initial)
        };
        self.modal = Some(ModalState::InputPrompt {
            title: title.into(),
            hint: hint.into(),
            input,
            on_submit,
            error: None,
        });
    }

    pub fn open_text_editor(&mut self, doc: LoadedDoc) {
        self.modal = Some(ModalState::TextEditor(TextEditorModal::from_doc(doc)));
    }

    pub fn take_prompt_value(&mut self, tab: WorkspaceTab, key: &str) -> Option<String> {
        let matches = self
            .last_prompt_value
            .as_ref()
            .is_some_and(|(t, k, _)| *t == tab && k == key);
        if matches {
            self.last_prompt_value.take().map(|(_, _, val)| val)
        } else {
            None
        }
    }

    pub fn toggle_lang(&mut self) {
        self.lang = self.lang.toggle();
        crate::i18n::set_language(Some(self.lang.to_app()));
        let msg = format!(
            "{}: {}",
            tr(self.lang, "语言已切换", "Language switched"),
            self.lang.short_label()
        );
        self.set_toast(true, msg);
    }

    pub fn toggle_theme(&mut self) {
        self.theme.toggle();
        let name = if self.theme.is_mono() { "Mono" } else { "Dark" };
        self.set_toast(
            true,
            format!(
                "{}: {name}",
                tr(self.lang, "主题已切换", "Theme switched")
            ),
        );
    }

    pub fn spinner_char(&self) -> &'static str {
        const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        FRAMES[(self.tick as usize) % FRAMES.len()]
    }

    fn reset_rate_tracking(&mut self) {
        self.prev_upload_bytes = None;
        self.prev_download_bytes = None;
        self.up_bps = 0;
        self.down_bps = 0;
        self.prev_proxy_upload_bytes = None;
        self.prev_proxy_download_bytes = None;
        self.proxy_up_bps = 0;
        self.proxy_down_bps = 0;
        self.last_sample_instant = None;
    }

    pub fn apply_backend_event(&mut self, event: BackendEvent) {
        match event {
            BackendEvent::InstancesUpdated { rows, details } => {
                self.instances = rows;
                self.instance_details = details;
                let still_exists = self
                    .active_instance
                    .as_deref()
                    .is_some_and(|name| self.instances.iter().any(|r| r.instance.name == name));
                if !still_exists {
                    self.active_instance = self
                        .instances
                        .iter()
                        .find(|r| r.instance.kind == CoreKind::Core && r.pid.is_some())
                        .or_else(|| self.instances.iter().find(|r| r.pid.is_some()))
                        .or_else(|| self.instances.first())
                        .map(|r| r.instance.name.clone());
                    self.reset_rate_tracking();
                    self.runtime = None;
                    if let Some(inst) = self.active_instance.clone() {
                        self.send(UiCommand::SelectInstance(inst));
                    }
                }
                if let Some(d) = self.active_details() {
                    self.log_level = d.log_level;
                }
            }
            BackendEvent::RuntimeUpdated { instance, view } => {
                if self.active_instance.as_deref() != Some(instance.as_str()) {
                    return;
                }
                let now = Instant::now();
                let dt = self
                    .last_sample_instant
                    .map(|prev| now.duration_since(prev).as_secs_f64().max(0.1))
                    .unwrap_or(0.5);
                let up_total = view.snapshot.upload;
                let down_total = view.snapshot.download;
                let pup_total = view.snapshot.proxy_upload;
                let pdown_total = view.snapshot.proxy_download;

                if let (Some(prev_up), Some(prev_down)) =
                    (self.prev_upload_bytes, self.prev_download_bytes)
                {
                    let du = up_total.checked_sub(prev_up).unwrap_or(0);
                    let dd = down_total.checked_sub(prev_down).unwrap_or(0);
                    self.up_bps = ((du as f64) / dt).round() as u64;
                    self.down_bps = ((dd as f64) / dt).round() as u64;
                }
                if let (Some(prev_pu), Some(prev_pd)) =
                    (self.prev_proxy_upload_bytes, self.prev_proxy_download_bytes)
                {
                    let dpu = pup_total.checked_sub(prev_pu).unwrap_or(0);
                    let dpd = pdown_total.checked_sub(prev_pd).unwrap_or(0);
                    self.proxy_up_bps = ((dpu as f64) / dt).round() as u64;
                    self.proxy_down_bps = ((dpd as f64) / dt).round() as u64;
                }
                self.prev_upload_bytes = Some(up_total);
                self.prev_download_bytes = Some(down_total);
                self.prev_proxy_upload_bytes = Some(pup_total);
                self.prev_proxy_download_bytes = Some(pdown_total);
                self.last_sample_instant = Some(now);

                if self.up_history.len() >= THROUGHPUT_HISTORY_CAP {
                    self.up_history.pop_front();
                }
                self.up_history.push_back(self.up_bps);
                if self.down_history.len() >= THROUGHPUT_HISTORY_CAP {
                    self.down_history.pop_front();
                }
                self.down_history.push_back(self.down_bps);

                self.core_online = true;
                self.core_error = None;
                self.runtime = Some(*view);
            }
            BackendEvent::CoreOffline { instance, reason } => {
                if self.active_instance.as_deref() == Some(instance.as_str()) {
                    self.core_online = false;
                    self.core_error = reason.clone();
                    if reason.is_none() {
                        self.runtime = None;
                    }
                    self.reset_rate_tracking();
                }
            }
            BackendEvent::MonitorUpdated { instance, snapshot } => {
                if self.active_instance.as_deref() == Some(instance.as_str()) {
                    self.monitor_snapshot = Some(*snapshot);
                }
            }
            BackendEvent::NetworkStateUpdated(snapshot) => {
                self.network_state = Some(*snapshot);
            }
            BackendEvent::ExitProbeFinished(probe) => {
                self.last_exit_probe = Some(probe);
            }
            BackendEvent::RouteExplained(exp) => {
                self.last_route_explanation = Some(*exp);
            }
            BackendEvent::FakeIpResolved(reply) => {
                self.last_fake_ip = Some(*reply);
            }
            BackendEvent::CoreDocLoaded { instance: _, doc } => {
                self.loaded_doc_seq = self.loaded_doc_seq.saturating_add(1);
                match doc {
                    Ok(d) => self.loaded_doc = Some(d),
                    Err(e) => self.set_toast(false, e),
                }
            }
            BackendEvent::RoutingDocLoaded { instance: _, doc } => {
                self.routing_doc_seq = self.routing_doc_seq.saturating_add(1);
                match doc {
                    Ok(d) => {
                        self.routing_doc = Some(d);
                        self.routing_doc_error = None;
                    }
                    Err(e) => {
                        self.routing_doc = None;
                        self.routing_doc_error = Some(e);
                    }
                }
            }
            BackendEvent::NodeSourcesLoaded {
                instance: _,
                sources,
            } => match sources {
                Ok(list) => self.node_sources = list,
                Err(e) => self.set_toast(false, e),
            },
            BackendEvent::NodesDocLoaded { instance: _, doc } => {
                self.loaded_doc_seq = self.loaded_doc_seq.saturating_add(1);
                match doc {
                    Ok(d) => self.loaded_doc = Some(d),
                    Err(e) => self.set_toast(false, e),
                }
            }
            BackendEvent::NodeTagsLoaded { instance: _, tags } => {
                self.node_tags = tags;
            }
            BackendEvent::SubscriptionNodesLoaded { instance: _, nodes } => {
                self.subscription_nodes = nodes;
            }
            BackendEvent::SaveCompleted {
                instance: _,
                kind: _,
                ok,
                message,
            } => {
                self.set_toast(ok, message);
            }
            BackendEvent::DiagStarted {
                operation_id,
                label,
            } => {
                self.active_diag_op = Some(operation_id);
                self.diag_report = None;
                self.set_toast(true, label);
            }
            BackendEvent::DiagReportUpdated(report) => {
                let terminal = report.state.terminal();
                if self.active_diag_op.as_deref() == Some(report.operation_id.as_str()) && terminal
                {
                    self.active_diag_op = None;
                }
                self.diag_report = Some(*report);
            }
            BackendEvent::GroupDiagnosticsFinished {
                instance: _,
                report,
            } => {
                self.last_group_diagnostics = Some(*report);
            }
            BackendEvent::LogLevelUpdated { instance, level } => {
                if self.active_instance.as_deref() == Some(instance.as_str()) {
                    self.log_level = level;
                }
            }
            BackendEvent::LogSessionsLoaded { source, sessions } => {
                if self.log_source.as_deref() == Some(source.as_str())
                    || self.log_source.is_none()
                {
                    self.log_source = Some(source);
                    self.log_sessions = sessions;
                }
            }
            BackendEvent::LogsAppended {
                source,
                lines,
                reset,
            } => {
                if self.log_source.as_deref() == Some(source.as_str())
                    || self.log_source.is_none()
                {
                    self.log_source = Some(source);
                    if reset {
                        self.log_lines.clear();
                    }
                    for line in lines {
                        if self.log_lines.len() >= LOG_BUFFER_CAP {
                            self.log_lines.pop_front();
                        }
                        self.log_lines.push_back(line);
                    }
                }
            }
            BackendEvent::TuiLogUpdated { lines } => {
                self.tui_log_lines = lines;
            }
            BackendEvent::StaleSessionPrompt { instance, message } => {
                self.open_confirm(
                    format!("{} ({instance})", tr(self.lang, "发现残留会话", "Stale Session")),
                    format!(
                        "{message}\n\n{}",
                        tr(
                            self.lang,
                            "是否清理旧会话元数据并强制启动？",
                            "Discard stale session metadata and force start?"
                        )
                    ),
                    ConfirmAction::Command(UiCommand::ForceStartInstance { instance }),
                    true,
                );
            }
            BackendEvent::ElevationRequired {
                instance,
                message,
                expected_pid,
            } => {
                let can_unix_elevate = self
                    .instance_details
                    .get(&instance)
                    .is_some_and(|d| d.elevation_supported);
                if can_unix_elevate {
                    self.open_confirm(
                        format!("{} ({instance})", tr(self.lang, "需要 TUN 提权", "TUN Elevation Required")),
                        format!(
                            "{message}\n\n{}",
                            tr(
                                self.lang,
                                "是否准备 sudo 提权握手并启用 TUN？",
                                "Prepare sudo elevation hand-off to enable TUN?"
                            )
                        ),
                        ConfirmAction::Command(UiCommand::PrepareElevation {
                            instance,
                            expected_pid,
                        }),
                        false,
                    );
                } else {
                    self.set_toast(false, message);
                }
            }
            BackendEvent::ElevationOfferReady(offer) => {
                self.modal = Some(ModalState::UnixElevation(offer));
            }
            BackendEvent::ConfigRegenerated {
                instance: _,
                message,
            } => {
                self.set_toast(true, message);
            }
            BackendEvent::Busy(label) => {
                self.busy_label = label;
            }
            BackendEvent::Toast { ok, message } => {
                self.set_toast(ok, message);
            }
        }
    }
}
