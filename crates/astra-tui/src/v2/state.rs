//! Central reactive state for Astra TUI v2, cleanly decoupled from per-workspace state structs.
use crate::client::core_link::FakeIpLookupReply;
use crate::client::protocol::{InstanceDetails, Row};
use crate::v2::{
    action::{
        BackendEvent, DocKind, ElevationOffer, ExitProbeResult, LoadedDoc, LogSessionEntry,
        SystemInfoSnapshot, UiCommand, WorkspaceTab,
    },
    i18n::{tr, Lang},
    modals::{ConfirmAction, ModalState, PromptTarget, TextEditorModal},
    theme::Theme,
    ws_control, ws_logs, ws_profiles, ws_routing, ws_settings, ws_traffic,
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
pub const CMD_CHANNEL_CAP: usize = 256;
pub const EVENT_CHANNEL_CAP: usize = 512;

#[derive(Clone, Debug)]
pub enum QueuedModal {
    StaleSessionPrompt {
        instance: String,
        message: String,
    },
    ElevationRequired {
        instance: String,
        message: String,
        expected_pid: Option<u32>,
    },
    ElevationOffer(ElevationOffer),
}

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
    pub cmd_tx: mpsc::Sender<UiCommand>,

    pub manager_online: bool,
    pub manager_error: Option<String>,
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
    pub explain_epoch: u64,
    pub fake_ip_epoch: u64,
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
    pub log_total_seq: u64,
    pub log_level: LogLevel,
    pub tui_log_lines: Vec<String>,
    pub tui_log_total_seq: u64,
    pub tui_log_enabled: bool,

    pub toast: Option<ToastState>,
    pub busy_label: Option<String>,
    pub tick: u64,
    pub modal: Option<ModalState>,
    pub queued_modals: VecDeque<QueuedModal>,
    pub external_drafts: HashMap<(String, DocKind), PathBuf>,
    pub last_prompt_value: Option<(WorkspaceTab, String, String)>,
    pub pending_elevation_handoff: Option<ElevationOffer>,
    pub should_quit: bool,
    pub mouse_enabled: bool,

    pub preferences: crate::client::preferences::Preferences,
    pub preferences_path: Option<PathBuf>,
    pub preferences_error: Option<String>,
    pub system_info: Option<SystemInfoSnapshot>,

    // Per-workspace isolated state structs owned by Wave 2 workers.
    pub control: ws_control::State,
    pub traffic: ws_traffic::State,
    pub routing: ws_routing::State,
    pub profiles: ws_profiles::State,
    pub logs: ws_logs::State,
    pub settings: ws_settings::State,
}

impl AppState {
    pub fn new(
        endpoint: PathBuf,
        context: crate::windows::Context,
        launch: crate::windows::Launch,
        cmd_tx: mpsc::Sender<UiCommand>,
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
            manager_online: true,
            manager_error: None,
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
            explain_epoch: 0,
            fake_ip_epoch: 0,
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
            log_total_seq: 0,
            log_level: LogLevel::Info,
            tui_log_lines: Vec::new(),
            tui_log_total_seq: 0,
            tui_log_enabled,
            toast: None,
            busy_label: None,
            tick: 0,
            modal: None,
            queued_modals: VecDeque::new(),
            external_drafts: HashMap::new(),
            last_prompt_value: None,
            pending_elevation_handoff: None,
            should_quit: false,
            mouse_enabled: true,
            preferences: Default::default(),
            preferences_path: None,
            preferences_error: None,
            system_info: None,
            control: ws_control::State::default(),
            traffic,
            routing,
            profiles,
            logs: ws_logs::State::default(),
            settings: ws_settings::State::default(),
        }
    }

    pub fn send(&self, cmd: UiCommand) {
        let _ = self.cmd_tx.try_send(cmd);
    }

    pub fn active_boot_id(&self) -> Option<&str> {
        self.runtime
            .as_ref()
            .and_then(|rv| rv.telemetry.as_ref())
            .map(|t| t.host_boot_id.as_str())
            .filter(|id| !id.is_empty())
            .or_else(|| {
                self.active_details()
                    .and_then(|d| d.boot_id.as_deref())
                    .filter(|id| !id.is_empty())
            })
    }

    fn clear_instance_scoped_state(&mut self) {
        self.runtime = None;
        self.core_online = false;
        self.core_error = None;
        self.reset_rate_tracking();
        self.up_history.clear();
        self.down_history.clear();
        self.last_exit_probe = None;
        self.last_route_explanation = None;
        self.last_fake_ip = None;
        self.last_group_diagnostics = None;
        self.monitor_snapshot = None;
        self.routing_doc = None;
        self.routing_doc_error = None;
        self.routing_doc_seq = self.routing_doc_seq.saturating_add(1);
        self.loaded_doc = None;
        self.loaded_doc_seq = self.loaded_doc_seq.saturating_add(1);
        self.node_sources.clear();
        self.node_tags.clear();
        self.subscription_nodes.clear();

        if let Some(d) = self.active_details() {
            self.log_level = d.log_level;
        }

        // Reset instance-local selections and caches across workspaces.
        self.control.selected_group = 0;
        self.control.selected_member = 0;
        self.control.group_scroll = 0;
        self.control.member_scroll = 0;
        self.control.filter = crate::kit::TextInput::default();
        self.control.filter_active = false;
        self.control.chain_note_group = None;

        self.traffic.selected_conn_key = None;
        self.traffic.selected_conn = 0;
        self.traffic.selected_dns = 0;
        self.traffic.conn_scroll = 0;
        self.traffic.dns_scroll = 0;

        self.routing.selected_rule = 0;
        self.routing.rules_scroll = 0;
        self.routing.rule_form = None;
        self.routing.default_action_input = None;

        self.profiles.selected_source = 0;
        self.profiles.selected_node = 0;
        self.profiles.source_scroll = 0;
        if self.active_kind() != Some(CoreKind::Core) {
            self.profiles.doc_target = ws_profiles::DocTarget::Core;
        }

        if !self.tui_log_enabled {
            self.log_source = None;
            self.log_sessions.clear();
            self.log_lines.clear();
            self.log_total_seq = 0;
            self.logs.scroll = 0;
            self.logs.selected_line = None;
            self.logs.cleared_after_seq = 0;
            self.logs.selected_session = None;
            self.logs.follow = true;
            self.logs.paused = false;
        }
    }

    pub fn select_instance(&mut self, name: impl Into<String>) {
        let name = name.into();
        let changed = self.active_instance.as_deref() != Some(name.as_str());
        if changed {
            self.active_instance = Some(name.clone());
            self.clear_instance_scoped_state();
        }
        if let Some(pos) = self
            .instances
            .iter()
            .position(|r| r.instance.name == name.as_str())
        {
            self.control.selected_instance = pos;
        }
        self.send(UiCommand::SelectInstance(name));
        self.load_tab_resources(changed);
    }

    pub fn switch_tab(&mut self, tab: WorkspaceTab) {
        self.tab = tab;
        self.load_tab_resources(false);
    }

    fn load_tab_resources(&mut self, force_instance_switch: bool) {
        match self.tab {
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
                    if (self.node_tags.is_empty() || force_instance_switch)
                        && self.active_kind() == Some(CoreKind::Core)
                    {
                        if let Some(instance) = self.active_instance_name().map(str::to_owned) {
                            self.send(UiCommand::LoadNodeTags { instance });
                        }
                    }
                }
                if (self.routing_doc.is_none() || force_instance_switch)
                    && self.active_kind() == Some(CoreKind::Core)
                {
                    if let Some(instance) = self.active_instance_name().map(str::to_owned) {
                        self.send(UiCommand::LoadRoutingDoc { instance });
                    }
                }
            }
            WorkspaceTab::Profiles => {
                if let Some(instance) = self.active_instance_name().map(str::to_owned) {
                    if force_instance_switch
                        || self.loaded_doc.as_ref().is_none_or(|d| d.instance != instance)
                    {
                        self.send(UiCommand::LoadCoreDoc {
                            instance: instance.clone(),
                        });
                    }
                    if self.active_kind() == Some(CoreKind::Core) {
                        if force_instance_switch || self.node_sources.is_empty() {
                            self.send(UiCommand::LoadNodeSources {
                                instance: instance.clone(),
                            });
                        }
                        if force_instance_switch || self.node_tags.is_empty() {
                            self.send(UiCommand::LoadNodeTags {
                                instance: instance.clone(),
                            });
                        }
                        if force_instance_switch || self.subscription_nodes.is_empty() {
                            self.send(UiCommand::LoadSubscriptionNodes { instance });
                        }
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
                        || (force_instance_switch && !self.tui_log_enabled)
                    {
                        self.log_source = Some(source.clone());
                        self.log_lines.clear();
                        self.log_total_seq = 0;
                        self.logs.cleared_after_seq = 0;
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
            WorkspaceTab::Settings => {
                self.send(UiCommand::LoadSystemInfo);
            }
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

    pub fn register_external_draft(&mut self, instance: String, kind: DocKind, path: PathBuf) {
        self.external_drafts.insert((instance, kind), path);
    }

    pub fn queue_or_open_modal(&mut self, item: QueuedModal) {
        if self.modal.is_some() {
            let duplicate = self.queued_modals.iter().any(|existing| match (existing, &item) {
                (
                    QueuedModal::StaleSessionPrompt { instance: a, .. },
                    QueuedModal::StaleSessionPrompt { instance: b, .. },
                ) => a == b,
                (
                    QueuedModal::ElevationRequired { instance: a, .. },
                    QueuedModal::ElevationRequired { instance: b, .. },
                ) => a == b,
                (
                    QueuedModal::ElevationOffer(a),
                    QueuedModal::ElevationOffer(b),
                ) => a.ticket == b.ticket && a.instance == b.instance,
                _ => false,
            });
            if !duplicate {
                self.queued_modals.push_back(item);
                if matches!(self.modal, Some(ModalState::TextEditor(_))) {
                    self.set_toast(
                        true,
                        tr(
                            self.lang,
                            "后台弹窗已排队，将在关闭编辑器后显示",
                            "Prompt queued; will appear after closing editor",
                        ),
                    );
                }
            }
            return;
        }
        self.present_queued_modal(item);
    }

    pub fn drain_queued_modal(&mut self) {
        if self.modal.is_some() {
            return;
        }
        if let Some(item) = self.queued_modals.pop_front() {
            self.present_queued_modal(item);
        }
    }

    fn present_queued_modal(&mut self, item: QueuedModal) {
        match item {
            QueuedModal::StaleSessionPrompt { instance, message } => {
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
            QueuedModal::ElevationRequired {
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
                        format!(
                            "{} ({instance})",
                            tr(self.lang, "需要 TUN 提权", "TUN Elevation Required")
                        ),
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
            QueuedModal::ElevationOffer(offer) => {
                self.modal = Some(ModalState::UnixElevation(offer));
            }
        }
    }

    pub fn cancel_pending_elevation(&mut self) {
        if let Some(ModalState::UnixElevation(offer)) = self.modal.take() {
            self.send(UiCommand::CancelElevation {
                instance: offer.instance,
                ticket: offer.ticket,
            });
        }
        if let Some(offer) = self.pending_elevation_handoff.take() {
            self.send(UiCommand::CancelElevation {
                instance: offer.instance,
                ticket: offer.ticket,
            });
        }
        let mut remaining = VecDeque::new();
        while let Some(item) = self.queued_modals.pop_front() {
            match item {
                QueuedModal::ElevationOffer(offer) => {
                    self.send(UiCommand::CancelElevation {
                        instance: offer.instance,
                        ticket: offer.ticket,
                    });
                }
                other => remaining.push_back(other),
            }
        }
        self.queued_modals = remaining;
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

    pub fn set_lang(&mut self, lang: Lang) {
        self.lang = lang;
        crate::i18n::set_language(Some(lang.to_app()));
        let msg = format!(
            "{}: {}",
            tr(self.lang, "语言已切换", "Language switched"),
            self.lang.short_label()
        );
        self.set_toast(true, msg);
    }

    pub fn toggle_lang(&mut self) {
        let next = self.lang.toggle();
        self.set_lang(next);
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
                self.manager_online = true;
                self.manager_error = None;
                self.instances = rows;
                self.instance_details = details;
                let still_exists = self
                    .active_instance
                    .as_deref()
                    .is_some_and(|name| self.instances.iter().any(|r| r.instance.name == name));
                if !still_exists {
                    let chosen = self
                        .instances
                        .iter()
                        .find(|r| r.instance.kind == CoreKind::Core && r.pid.is_some())
                        .or_else(|| self.instances.iter().find(|r| r.pid.is_some()))
                        .or_else(|| self.instances.first())
                        .map(|r| r.instance.name.clone());
                    if let Some(inst) = chosen {
                        self.select_instance(inst);
                    } else {
                        self.active_instance = None;
                        self.clear_instance_scoped_state();
                    }
                }
                if let Some(d) = self.active_details() {
                    self.log_level = d.log_level;
                }
            }
            BackendEvent::ManagerOffline { error } => {
                self.manager_online = false;
                self.manager_error = Some(error);
                self.core_online = false;
                self.reset_rate_tracking();
            }
            BackendEvent::RuntimeUpdated { instance, view } => {
                if self.active_instance.as_deref() != Some(instance.as_str()) {
                    return;
                }
                let old_boot = self
                    .runtime
                    .as_ref()
                    .and_then(|rv| rv.telemetry.as_ref())
                    .map(|t| t.host_boot_id.as_str());
                let new_boot = view.telemetry.as_ref().map(|t| t.host_boot_id.as_str());
                if let (Some(old_b), Some(new_b)) = (old_boot, new_boot) {
                    if old_b != new_b {
                        self.last_route_explanation = None;
                        self.last_fake_ip = None;
                        self.last_exit_probe = None;
                        self.explain_epoch = self.explain_epoch.saturating_add(1);
                        self.fake_ip_epoch = self.fake_ip_epoch.saturating_add(1);
                    }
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
                if self.active_instance.as_deref() == Some(probe.instance.as_str()) {
                    self.last_exit_probe = Some(probe);
                }
            }
            BackendEvent::RouteExplained(exp) => {
                self.last_route_explanation = Some(*exp);
            }
            BackendEvent::RouteExplainedScoped {
                instance,
                boot_id,
                seq,
                explanation,
            } => {
                if self.active_instance.as_deref() != Some(instance.as_str()) {
                    return;
                }
                if let (Some(cur), Some(incoming)) = (self.active_boot_id(), boot_id.as_deref()) {
                    if cur != incoming {
                        return;
                    }
                }
                if seq < self.explain_epoch {
                    return;
                }
                self.explain_epoch = seq;
                self.last_route_explanation = Some(*explanation);
            }
            BackendEvent::FakeIpResolved(reply) => {
                if self.active_instance.as_deref() == Some(reply.instance.as_str()) {
                    self.last_fake_ip = Some(*reply);
                }
            }
            BackendEvent::FakeIpResolvedScoped {
                instance,
                boot_id,
                seq,
                reply,
            } => {
                if self.active_instance.as_deref() != Some(instance.as_str()) {
                    return;
                }
                let incoming_boot = boot_id.as_deref().or(reply.boot_id.as_deref());
                if let (Some(cur), Some(inc)) = (self.active_boot_id(), incoming_boot) {
                    if cur != inc {
                        return;
                    }
                }
                if seq < self.fake_ip_epoch {
                    return;
                }
                self.fake_ip_epoch = seq;
                self.last_fake_ip = Some(*reply);
            }
            BackendEvent::CoreDocLoaded { instance, doc } => {
                if self.active_instance.as_deref() != Some(instance.as_str()) {
                    return;
                }
                self.loaded_doc_seq = self.loaded_doc_seq.saturating_add(1);
                match doc {
                    Ok(d) => self.loaded_doc = Some(d),
                    Err(e) => self.set_toast(false, e),
                }
            }
            BackendEvent::RoutingDocLoaded { instance, doc } => {
                if self.active_instance.as_deref() != Some(instance.as_str()) {
                    return;
                }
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
            BackendEvent::NodeSourcesLoaded { instance, sources } => {
                if self.active_instance.as_deref() != Some(instance.as_str()) {
                    return;
                }
                match sources {
                    Ok(list) => self.node_sources = list,
                    Err(e) => self.set_toast(false, e),
                }
            }
            BackendEvent::NodesDocLoaded { instance, doc } => {
                if self.active_instance.as_deref() != Some(instance.as_str()) {
                    return;
                }
                self.loaded_doc_seq = self.loaded_doc_seq.saturating_add(1);
                match doc {
                    Ok(d) => self.loaded_doc = Some(d),
                    Err(e) => self.set_toast(false, e),
                }
            }
            BackendEvent::NodeTagsLoaded { instance, tags } => {
                if self.active_instance.as_deref() == Some(instance.as_str()) {
                    self.node_tags = tags;
                }
            }
            BackendEvent::SubscriptionNodesLoaded { instance, nodes } => {
                if self.active_instance.as_deref() == Some(instance.as_str()) {
                    self.subscription_nodes = nodes;
                }
            }
            BackendEvent::SaveCompleted {
                instance,
                kind,
                ok,
                message,
            } => {
                if ok {
                    if let Some(draft_path) = self.external_drafts.remove(&(instance.clone(), kind.clone())) {
                        remove_draft_file_async(draft_path);
                    }
                }
                let editor_matches = matches!(
                    &self.modal,
                    Some(ModalState::TextEditor(ed))
                        if ed.saving && ed.instance == instance && doc_kinds_match(&ed.kind, &kind)
                );
                if editor_matches {
                    if ok {
                        self.modal = None;
                        self.set_toast(true, message);
                        self.drain_queued_modal();
                    } else if let Some(ModalState::TextEditor(ed)) = &mut self.modal {
                        ed.saving = false;
                        ed.validation_error = Some(message.clone());
                        self.set_toast(false, message);
                    }
                } else if !ok {
                    if let Some(draft_path) = self.external_drafts.get(&(instance, kind)) {
                        self.set_toast(
                            false,
                            format!("{message} (draft kept: {})", draft_path.display()),
                        );
                    } else {
                        self.set_toast(false, message);
                    }
                } else {
                    self.set_toast(true, message);
                }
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
                let terminal_done = report.state.terminal() && !report.has_more;
                if self.active_diag_op.as_deref() == Some(report.operation_id.as_str())
                    && terminal_done
                {
                    self.active_diag_op = None;
                }
                // Preserve authoritative terminal report if a stale non-terminal page arrives later.
                let already_terminal = self.diag_report.as_ref().is_some_and(|prev| {
                    prev.operation_id == report.operation_id
                        && prev.state.terminal()
                        && !prev.has_more
                        && !terminal_done
                });
                if !already_terminal {
                    self.diag_report = Some(*report);
                }
            }
            BackendEvent::DiagFailed {
                operation_id,
                message,
            } => {
                if self.active_diag_op.as_deref() == Some(operation_id.as_str()) {
                    self.active_diag_op = None;
                }
                self.set_toast(false, message);
            }
            BackendEvent::GroupDiagnosticsFinished { instance, report } => {
                if self.active_instance.as_deref() == Some(instance.as_str()) {
                    self.last_group_diagnostics = Some(*report);
                }
            }
            BackendEvent::LogLevelUpdated { instance, level } => {
                if let Some(d) = self.instance_details.get_mut(&instance) {
                    d.log_level = level;
                }
                let matches_source = self
                    .log_source
                    .as_deref()
                    .filter(|s| *s != "@tui")
                    == Some(instance.as_str());
                if matches_source || self.active_instance.as_deref() == Some(instance.as_str()) {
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
                        self.log_total_seq = 0;
                        self.logs.cleared_after_seq = 0;
                    }
                    for line in lines {
                        if self.log_lines.len() >= LOG_BUFFER_CAP {
                            self.log_lines.pop_front();
                        }
                        self.log_lines.push_back(line);
                        self.log_total_seq = self.log_total_seq.saturating_add(1);
                    }
                }
            }
            BackendEvent::TuiLogUpdated { lines } => {
                for line in lines {
                    if self.tui_log_lines.len() >= LOG_BUFFER_CAP {
                        let excess = self.tui_log_lines.len() + 1 - LOG_BUFFER_CAP;
                        self.tui_log_lines.drain(..excess);
                    }
                    self.tui_log_lines.push(line);
                    self.tui_log_total_seq = self.tui_log_total_seq.saturating_add(1);
                }
            }
            BackendEvent::StaleSessionPrompt { instance, message } => {
                self.queue_or_open_modal(QueuedModal::StaleSessionPrompt { instance, message });
            }
            BackendEvent::ElevationRequired {
                instance,
                message,
                expected_pid,
            } => {
                self.queue_or_open_modal(QueuedModal::ElevationRequired {
                    instance,
                    message,
                    expected_pid,
                });
            }
            BackendEvent::ElevationOfferReady(offer) => {
                self.queue_or_open_modal(QueuedModal::ElevationOffer(offer));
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
            BackendEvent::SystemInfoLoaded(info) => {
                self.system_info = Some(*info);
            }
            BackendEvent::PreferencesLoaded {
                path,
                preferences,
                error,
            } => {
                self.preferences_path = Some(path);
                self.preferences = preferences.clone();
                self.preferences_error = error;
                self.settings.sync_from_preferences(&preferences);
            }
            BackendEvent::PreferencesSaveFailed { path, error } => {
                self.preferences_path = Some(path);
                self.preferences_error = Some(error);
            }
        }
    }
}

fn doc_kinds_match(a: &DocKind, b: &DocKind) -> bool {
    match (a, b) {
        (DocKind::Core, DocKind::Core) | (DocKind::Routing, DocKind::Routing) => true,
        (DocKind::Nodes(pa), DocKind::Nodes(pb)) => {
            pa.is_none() || pb.is_none() || pa == pb
        }
        _ => false,
    }
}

fn remove_draft_file_async(path: PathBuf) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn_blocking(move || {
            let _ = std::fs::remove_file(&path);
        });
    } else {
        let _ = std::fs::remove_file(&path);
    }
}
