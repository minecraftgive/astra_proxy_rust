use crate::client::commands::{Id, Scope, SPECS};
use crate::client::{
    drafts,
    editor::{Editor, EditorScope},
    i18n::t,
    logs,
    protocol::*,
    tr,
};
use anyhow::{Context, Result};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    time::Instant,
};

#[derive(Clone)]
pub enum Prompt {
    AddName,
    Config(String),
    Clone(String),
    Remove(String),
    ForceStart(String),
    ForceTakeover {
        instance: String,
        stale_pid: Option<u32>,
    },
    Remedy(Remedy),
    Shutdown,
    Discard,
    OverwriteConflict {
        scope: EditorScope,
        path: Option<PathBuf>,
    },
    QuitUnsaved,
    Import,
    ImportNode(crate::client::import::MergeMode),
    ImportRule(crate::client::import::MergeMode),
    AttachNodeFile,
    AddSubscription,
    DetachNodeFile {
        name: String,
        path: PathBuf,
        label: String,
    },
    ExportConfig {
        text: String,
    },
    ExportNode {
        text: String,
        share: bool,
    },
    ExportNodeDestination {
        text: String,
        share: bool,
        clipboard: bool,
    },
    ImportNodeSelection {
        name: String,
        path: PathBuf,
        candidates: crate::client::import::NodeImport,
        selected: Vec<usize>,
        cursor: usize,
        mode: crate::client::import::MergeMode,
    },
    ExportRule {
        text: String,
    },
    ExportTerminal {
        text: String,
    },
    ImportConfirm {
        text: String,
        nodes_toml: Option<String>,
        routing_toml: Option<String>,
        notices: String,
    },
    Explain(String),
    CloseAll {
        name: String,
        pid: Option<u32>,
    },
    /// A sudo-launched core takes over the TUN listener.
    ElevateTun {
        name: String,
        pid: Option<u32>,
    },
    /// Find on a list page; Enter jumps to the next match.
    Find(usize),
    /// Confirm stopping an active core that currently has live connections (DESIGN.md §0.5).
    StopActive {
        name: String,
        active_connections: usize,
    },
    /// Prompt for a core control socket path to enter Direct Core mode (DESIGN.md §1.4).
    DirectCoreSocket,
}
impl Prompt {
    pub fn picker(&self) -> bool {
        matches!(
            self,
            Self::ExportNodeDestination { .. } | Self::ImportNodeSelection { .. }
        )
    }
    pub fn allows_multiline_input(&self) -> bool {
        matches!(self, Self::ImportNode(_) | Self::Import)
    }
    pub fn confirmation(&self) -> bool {
        matches!(
            self,
            Self::Remove(_)
                | Self::ForceStart(_)
                | Self::ForceTakeover { .. }
                | Self::Remedy(_)
                | Self::Shutdown
                | Self::Discard
                | Self::OverwriteConflict { .. }
                | Self::QuitUnsaved
                | Self::DetachNodeFile { .. }
                | Self::ImportConfirm { .. }
                | Self::CloseAll { .. }
                | Self::ElevateTun { .. }
                | Self::StopActive { .. }
        )
    }
    pub fn title(&self) -> &str {
        match self {
            Self::AddName => t("Name (1–24: a-z, 0-9, -_)"),
            Self::Find(_) => t("Find (Enter jumps to the next match)"),
            Self::Config(_) => t("Configuration path"),
            Self::Clone(_) => t("Copy to path"),
            Self::Remove(_) => t("Remove profile from list? Configuration file on disk is kept."),
            Self::ForceStart(_) => t("Force start and replace previous sessions?"),
            Self::ForceTakeover { .. } => t("Take over stale session and start?"),
            Self::Remedy(Remedy::ReallocatePort { .. }) => t("Cannot start proxy: local port occupied"),
            Self::Remedy(Remedy::ElevateTun { .. }) => t("Administrator permission required for TUN"),
            Self::Remedy(Remedy::ForceTakeover { .. }) => t("Take over stale session and start?"),
            Self::Remedy(Remedy::ClearDiagnosticLatch) => t("Clear stale diagnostic lock?"),
            Self::Shutdown => t("Disconnect all proxies and stop manager?"),
            Self::Discard => t("Discard changes?"),
            Self::OverwriteConflict { .. } => t("Overwrite disk with current draft?"),
            Self::QuitUnsaved => t("Save changes before quitting?"),
            Self::Import => t("Import config, nodes or proxy share links"),
            Self::ImportNode(_) => t("Import node files, TOML or share links"),
            Self::ImportNodeSelection { .. } => t("Select nodes to import"),
            Self::ImportRule(_) => t("Import rules TOML"),
            Self::AttachNodeFile => t("Attach or create external node file path"),
            Self::AddSubscription => t("Add subscription node file (URL or name URL)"),
            Self::DetachNodeFile { .. } => t("Detach external node file from profile?"),
            Self::ExportConfig { .. } => t("Export configuration to path"),
            Self::ExportNode { .. } => {
                t("Export nodes to file or folder (missing folders are created)")
            }
            Self::ExportNodeDestination { .. } => t("Export selected nodes"),
            Self::ExportRule { .. } => t("Export selected rule to path"),
            Self::ExportTerminal { .. } => t("Export terminal proxy commands to path"),
            Self::ImportConfirm { .. } => t("Replace current draft with imported content?"),
            Self::Explain(_) => {
                t("Route query: host[:port] [udp] [ip] [inbound] [process] (example.com:443)")
            }
            Self::CloseAll { .. } => t("Close all current connections?"),
            Self::ElevateTun { .. } => t("Switch running core to administrator privilege?"),
            Self::StopActive { .. } => t("Stop core with active connections?"),
            Self::DirectCoreSocket => t("Core control socket path"),
        }
    }
}

#[derive(Clone, Copy)]
pub enum Operation {
    UpdateSubscriptions,
    Start,
    ForceStart,
    Stop,
    Restart,
    Reload,
    Activate,
    Edit,
    Logs,
    Config,
    Copy,
    Remove,
    Diagnostics,
    NetTools,
    Explain,
    ExportConfig,
    ExportTerminal,
}
impl Operation {
    pub fn label(self) -> &'static str {
        t(match self {
            Self::Start => "Start",
            Self::ForceStart => "Force start",
            Self::Stop => "Stop",
            Self::Restart => "Restart",
            Self::Reload => "Reload",
            Self::Activate => "Use as active profile",
            Self::UpdateSubscriptions => "Update subscriptions",
            Self::Edit => "Edit",
            Self::Logs => "Logs",
            Self::Config => "Configuration path",
            Self::Copy => "Copy configuration",
            Self::Remove => "Remove",
            Self::Diagnostics => "Connectivity / Exit IP",
            Self::NetTools => "Network tools",
            Self::Explain => "Route explanation",
            Self::ExportConfig => "Export config",
            Self::ExportTerminal => "Copy terminal proxy commands to clipboard · F4",
        })
    }
}

pub fn working_dir() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
}

pub const SPARKLINE_SAMPLES: usize = 24;

pub struct RuntimeState {
    pub snapshot: Option<astra_model::runtime::Snapshot>,
    pub instance: String,
    pub error: String,
    pub manager_error: String,
    pub telemetry: Option<astra_model::runtime::RuntimeTelemetry>,
    pub process_metrics: Option<astra_model::runtime::ProcessMetrics>,
    pub sampled_at_ms: u64,
    pub received: Option<Instant>,
    pub baseline: Option<(
        astra_model::runtime::Snapshot,
        astra_model::runtime::RuntimeTelemetry,
    )>,
    pub rates_valid: bool,
    pub sample: Instant,
    pub rates: [u64; 2],
    pub direct_rates: [u64; 2],
    pub history: [std::collections::VecDeque<u64>; 2],
    pub pending_proxy_selection: Option<crate::client::live::PendingProxySelection>,
    /// Exit IPs measured by node tests, keyed by (profile, outbound); shown in the header.
    pub exit_ips: HashMap<(String, String), std::net::IpAddr>,
    /// Background exit IP and TCP latency rounds for the header.
    pub exit_probe: crate::client::exit_probe::Prober,
    /// Cached async DualExitProbe status for `1:概览 (Home)`.
    pub dual_exit: Option<DualExitStatus>,
}
impl Default for RuntimeState {
    fn default() -> Self {
        Self {
            snapshot: None,
            instance: String::new(),
            error: String::new(),
            manager_error: String::new(),
            telemetry: None,
            process_metrics: None,
            sampled_at_ms: 0,
            received: None,
            baseline: None,
            rates_valid: false,
            sample: Instant::now(),
            rates: [0, 0],
            direct_rates: [0, 0],
            history: Default::default(),
            pending_proxy_selection: None,
            exit_ips: HashMap::new(),
            exit_probe: Default::default(),
            dual_exit: None,
        }
    }
}

#[derive(Default)]
pub struct OverlayState {
    pub monitor: Option<crate::client::monitor::View>,
    pub diagnostics: Option<crate::client::diagnostics::View>,
    pub explanation: Option<crate::client::explanation::View>,
    pub open_nettools: bool,
    pub overlay_epoch: u64,
    pub scroll_reset_epoch: u64,
    pub help_open: bool,
    pub confirmation_accept: bool,
    pub prefilled_input: bool,
    pub refresh_paused: bool,
    pub notice_since: std::cell::RefCell<HashMap<String, Instant>>,
    pub notice_expiry: std::cell::Cell<Option<Instant>>,
    pub ready_editors: HashMap<String, Editor>,
    pub search_on_open: bool,
    pub details_supported: bool,
    pub operation_failed: bool,
    pub last_find: String,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub startup_context: Option<crate::client::windows::Context>,
    #[cfg(windows)]
    pub service_change: Option<tokio::task::JoinHandle<std::result::Result<bool, String>>>,
    pub preferences_path: Option<PathBuf>,
}

/// Recent notable event shown in Overview's Events card (DESIGN.md §1.3).
#[derive(Clone, Debug)]
pub struct UiEvent {
    pub timestamp: String,
    pub level: UiEventLevel,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiEventLevel {
    Success,
    Info,
    Warning,
    Danger,
}

pub struct Client {
    pub selected_profile: usize,
    pub active_profile: Option<String>,
    pub direct_core: Option<PathBuf>,
    pub log_source_override: Option<String>,
    pub ui_events: std::collections::VecDeque<UiEvent>,
    pub pane_focus: crate::client::navigation::PaneFocus,
    pub editor: Option<Editor>,
    pub node_editor: Option<Editor>,
    pub rule_editor: Option<Editor>,
    pub editor_error: Option<String>,
    pub pending_connect: Option<String>,
    pub pending_post_save_action: Option<Action>,
    pub prompt: Option<Prompt>,
    pub input: String,
    pub input_cursor: usize,
    pub prompt_error: Option<String>,
    pub drafts: HashMap<String, drafts::Draft>,
    pub node_drafts: HashMap<String, drafts::Draft>,
    pub routing_drafts: HashMap<String, drafts::Draft>,
    pub node_sources: Vec<NodeSourceInfo>,
    pub node_sources_instance: Option<String>,
    pub active_node_source: Option<PathBuf>,
    pub cached_node_tags: HashMap<String, Vec<String>>,
    pub cached_subscription_nodes: HashMap<String, BTreeMap<String, SubscriptionNodes>>,
    pub searches: HashMap<usize, String>,
    pub log_settings: HashMap<String, logs::Settings>,
    pub active_log: Option<String>,
    pub external_draft: Option<crate::client::external_editor::Draft>,
    pub state_dir: PathBuf,
    pub working_dir: PathBuf,
    pub terminals: crate::client::settings::TerminalState,
    pub runtime_picker: Option<(String, usize)>,
    pub live_state: crate::client::live::State,
    pub dns_state: crate::client::dns::State,
    pub tasks: crate::client::tasks::Tasks,
    pub program_info: crate::client::tasks::ProgramInformation,
    pub notify: std::sync::Arc<tokio::sync::Notify>,
    pub tui_viewer: Option<logs::Viewer>,
    pub page: usize,
    pub rows: Vec<Row>,
    pub message: String,
    pub viewer: Option<logs::Viewer>,
    pub details: HashMap<String, InstanceDetails>,
    pub preferences: crate::client::preferences::Preferences,
    pub runtime: RuntimeState,
    pub overlays: OverlayState,
    pub transient_undo: Option<crate::client::undo::TransientUndo>,
    pub persistent_rollback: crate::client::undo::PersistentRollbackState,
    pub toast: Option<crate::client::undo::Toast>,
    pub wizard: crate::client::wizard::WizardState,
    pub proxies: crate::client::proxies::ProxiesState,
    pub activity: crate::client::activity::ActivityState,
    pub rules: crate::client::rules::RulesState,
    pub doctor: crate::client::doctor::DoctorState,
    pub profiles: crate::client::profiles::ProfilesState,
    pub audit_trail: std::collections::VecDeque<crate::client::settings::AuditEntry>,
    pub settings_category: usize,
}
impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}
impl Client {
    pub fn new() -> Self {
        Self {
            selected_profile: 0,
            active_profile: None,
            direct_core: None,
            log_source_override: None,
            ui_events: Default::default(),
            pane_focus: Default::default(),
            editor: None,
            node_editor: None,
            rule_editor: None,
            editor_error: None,
            pending_connect: None,
            pending_post_save_action: None,
            prompt: None,
            input: String::new(),
            input_cursor: 0,
            prompt_error: None,
            drafts: HashMap::new(),
            node_drafts: HashMap::new(),
            routing_drafts: HashMap::new(),
            node_sources: Vec::new(),
            node_sources_instance: None,
            active_node_source: None,
            cached_node_tags: HashMap::new(),
            cached_subscription_nodes: HashMap::new(),
            searches: HashMap::new(),
            log_settings: HashMap::new(),
            active_log: None,
            external_draft: None,
            state_dir: PathBuf::new(),
            working_dir: working_dir(),
            terminals: Default::default(),
            runtime_picker: None,
            live_state: Default::default(),
            dns_state: Default::default(),
            program_info: Default::default(),
            tasks: Default::default(),
            notify: Default::default(),
            tui_viewer: None,
            page: 0,
            rows: vec![],
            message: String::new(),
            viewer: None,
            details: HashMap::new(),
            preferences: Default::default(),
            runtime: Default::default(),
            overlays: OverlayState::default(),
            transient_undo: None,
            persistent_rollback: Default::default(),
            toast: None,
            wizard: Default::default(),
            proxies: Default::default(),
            activity: Default::default(),
            rules: Default::default(),
            doctor: Default::default(),
            profiles: Default::default(),
            audit_trail: Default::default(),
            settings_category: 0,
        }
    }
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }
    pub fn is_direct_core(&self) -> bool {
        self.direct_core.is_some()
    }
    pub fn effective_log_source(&self) -> Option<String> {
        self.log_source_override
            .clone()
            .or_else(|| self.log_source())
    }
    pub fn push_event(&mut self, level: UiEventLevel, message: impl Into<String>) {
        let ts = chrono::Local::now().format("%H:%M:%S").to_string();
        if self.ui_events.len() >= 32 {
            self.ui_events.pop_back();
        }
        self.ui_events.push_front(UiEvent {
            timestamp: ts,
            level,
            message: message.into(),
        });
    }
    pub fn selected(&self) -> Option<&Row> {
        self.rows.get(self.selected_profile)
    }
    pub fn update_rows(&mut self, snapshot: RowsSnapshot) {
        self.overlays.details_supported = snapshot.details.is_some();
        self.details = snapshot.details.unwrap_or_default();
        self.rows = snapshot.rows;
        if self.active_profile.as_ref().is_some_and(|name| {
            !self.rows.iter().any(|r| &r.instance.name == name)
        }) {
            self.active_profile = None;
        }
        if self.active_profile.is_none() {
            self.active_profile = self
                .selected()
                .or_else(|| self.rows.first())
                .map(|r| r.instance.name.clone());
        }
        self.selected_profile = self.selected_profile.min(self.rows.len().saturating_sub(1));
        if !self.wizard.skipped
            && !self.wizard.open
            && crate::client::wizard::should_trigger_onboarding(
                &self.rows,
                &self.details,
                self.active_profile.as_deref(),
            )
        {
            self.wizard
                .open_for(self.active_profile.clone().or_else(|| Some("default".into())));
        }
        if let Some(monitor) = self.overlays.monitor.as_mut() {
            if let Some(row) = self.rows.iter().find(|r| r.instance.name == monitor.name) {
                monitor.pid = row.pid;
                let details = self.details.get(&row.instance.name);
                monitor.control_socket = details.and_then(|d| d.control_socket.clone());
                monitor.boot_id = details.and_then(|d| d.boot_id.clone());
            }
        }
        let active_name = self.active_core().map(|r| r.instance.name.clone());
        if self
            .node_editor
            .as_ref()
            .is_some_and(|editor| Some(editor.name.as_str()) != active_name.as_deref())
        {
            self.remember_node_draft();
            self.node_editor = None;
        }
        if self.node_sources_instance != active_name {
            self.node_sources.clear();
            self.node_sources_instance = None;
            self.active_node_source = None;
        }
        if self
            .rule_editor
            .as_ref()
            .is_some_and(|editor| Some(editor.name.as_str()) != active_name.as_deref())
        {
            self.remember_routing_draft();
            self.rule_editor = None;
        }
    }
    pub fn notify_info(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.overlays.operation_failed = false;
        self.message = message.clone();
        self.tasks.notice_result(&self.message, false);
        self.push_event(UiEventLevel::Info, message);
    }

    pub fn page_id(&self) -> crate::client::layout::PageId {
        crate::client::layout::PageId::from_sub_page(self.page)
    }

    pub fn rule_text_hash(&self) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        let ed = self.rule_editor.as_ref()?;
        if !ed.is_dirty() {
            return None;
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        ed.text().hash(&mut h);
        Some(h.finish())
    }

    pub fn set_mode_with_undo(&mut self, next_mode: astra_model::runtime::Mode) -> Input {
        use astra_model::runtime::{Command, Mode};
        let Some(snapshot) = self.live() else {
            return Input::Idle;
        };
        let previous_mode = snapshot.mode;
        if previous_mode == next_mode {
            return Input::Idle;
        }
        let instance = self.runtime.instance.clone();
        if !instance.is_empty() {
            self.record_transient_undo(
                format!(
                    "{}: {}",
                    t("Routing mode"),
                    match next_mode {
                        Mode::Rule => t("Rule"),
                        Mode::Global => t("Global"),
                        Mode::Direct => t("Direct"),
                    }
                ),
                crate::client::undo::InverseRuntimeOp::SetMode {
                    instance,
                    previous_mode,
                },
            );
        }
        self.runtime_action(Command::SetMode(next_mode))
    }

    pub fn add_quick_rule_for_connection(
        &mut self,
        conn: &astra_model::runtime::Connection,
        action: crate::client::activity::QuickRuleAction,
    ) -> Input {
        match crate::client::activity::quick_rule_spec(
            conn,
            self.activity.inspected.as_ref(),
            self.activity.quick_rule_dimension,
            action,
        ) {
            Ok(rule) => self.atomic_add_rule(rule, Some(0)),
            Err(err) => {
                self.notify_error(err);
                Input::Idle
            }
        }
    }

    pub fn notify_error(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.overlays.operation_failed = true;
        self.message = message.clone();
        self.tasks.notice_result(&self.message, true);
        self.overlays.scroll_reset_epoch = self.overlays.scroll_reset_epoch.wrapping_add(1);
        if self.active_editor().is_some() {
            self.editor_error = Some(message.clone());
            if let Some(editor) = self.active_editor_mut() {
                editor.banner_error = Some(message);
            }
        }
    }
    pub fn clear_editor_error(&mut self) {
        self.editor_error = None;
        if let Some(editor) = self.editor.as_mut() {
            editor.banner_error = None;
        }
        if let Some(editor) = self.node_editor.as_mut() {
            editor.banner_error = None;
        }
        if let Some(editor) = self.rule_editor.as_mut() {
            editor.banner_error = None;
        }
    }
    pub fn has_unsaved_drafts(&self) -> bool {
        self.editor.as_ref().is_some_and(Editor::is_dirty)
            || self.node_editor.as_ref().is_some_and(Editor::is_dirty)
            || self.rule_editor.as_ref().is_some_and(Editor::is_dirty)
            || self.drafts.values().any(|draft| draft.editor.is_dirty())
            || self
                .node_drafts
                .values()
                .any(|draft| draft.editor.is_dirty())
            || self
                .routing_drafts
                .values()
                .any(|draft| draft.editor.is_dirty())
    }
    pub fn activate_selected(&mut self) -> Input {
        let Some(row) = self.selected().cloned() else {
            return Input::Idle;
        };
        let name = row.instance.name;
        let input = self.activate_profile(name.clone());
        self.message = tr!("Active profile switched to {}", name);
        input
    }
    pub fn editor_toggle_connect(&mut self) -> Input {
        let Some(editor) = self.active_editor() else {
            return Input::Idle;
        };
        let name = editor.name.clone();
        let dirty = editor.is_dirty();
        let running = self
            .rows
            .iter()
            .find(|r| r.instance.name == name)
            .is_some_and(|r| r.pid.is_some());
        if dirty {
            self.pending_connect = Some(name);
            let input = self.run_command(Id::Save);
            if matches!(input, Input::Idle) {
                self.pending_connect = None;
            }
            return input;
        }
        self.pending_connect = None;
        Input::Run(
            if running {
                Action::Disconnect(name)
            } else {
                Action::Connect {
                    name: name.clone(),
                    takeover: self
                        .details
                        .get(&name)
                        .and_then(|d| d.inbound_takeover),
                    force: false,
                }
            },
            None,
        )
    }
    pub fn take_pending_action(&mut self) -> Option<Action> {
        self.pending_post_save_action.take()
    }
}
impl Client {
    pub fn active_editor(&self) -> Option<&Editor> {
        self.editor
            .as_ref()
            .or_else(|| {
                (self.page == crate::client::navigation::PROXIES)
                    .then_some(self.node_editor.as_ref())
                    .flatten()
            })
            .or_else(|| {
                (self.page == crate::client::navigation::RULES)
                    .then_some(self.rule_editor.as_ref())
                    .flatten()
            })
    }
    pub fn active_editor_mut(&mut self) -> Option<&mut Editor> {
        if self.editor.is_some() {
            self.editor.as_mut()
        } else if self.page == crate::client::navigation::PROXIES {
            self.node_editor.as_mut()
        } else if self.page == crate::client::navigation::RULES {
            self.rule_editor.as_mut()
        } else {
            None
        }
    }
    pub fn editing_nodes(&self) -> bool {
        self.editor.is_none()
            && self.page == crate::client::navigation::PROXIES
            && self.node_editor.is_some()
    }
    pub fn editing_routing(&self) -> bool {
        self.editor.is_none()
            && self.page == crate::client::navigation::RULES
            && self.rule_editor.is_some()
    }
    pub fn active_scope_and_path(&self) -> Option<(EditorScope, Option<PathBuf>)> {
        self.active_editor()
            .map(|editor| (editor.scope, editor.source_path.clone()))
    }
    pub fn draft_key(&self, name: &str) -> (String, PathBuf) {
        let path = self
            .rows
            .iter()
            .find(|r| r.instance.name == name)
            .map(|r| r.instance.config.clone())
            .unwrap_or_default();
        let key = format!("{}\n{}", name, path.to_string_lossy());
        (key, path)
    }
    pub fn node_draft_key(&self, name: &str, path: &std::path::Path) -> (String, PathBuf) {
        let key = format!("nodes:{name}\n{}", path.to_string_lossy());
        (key, path.to_path_buf())
    }
    pub fn default_nodes_path(&self, name: &str) -> PathBuf {
        self.active_node_source
            .clone()
            .or_else(|| self.node_sources.first().map(|source| source.path.clone()))
            .or_else(|| {
                self.rows
                    .iter()
                    .find(|r| r.instance.name == name)
                    .map(|r| astra_model::config::nodes::nodes_path_for(&r.instance.config))
            })
            .unwrap_or_default()
    }
    pub fn routing_draft_key(&self, name: &str) -> (String, PathBuf) {
        let path = self
            .rows
            .iter()
            .find(|r| r.instance.name == name)
            .map(|r| astra_model::config::routing::routing_path_for(&r.instance.config))
            .unwrap_or_default();
        let key = format!("routing:{name}\n{}", path.to_string_lossy());
        (key, path)
    }
    pub fn remember_node_draft(&mut self) {
        let Some(editor) = self.node_editor.clone() else {
            return;
        };
        let path = editor
            .source_path
            .clone()
            .unwrap_or_else(|| self.default_nodes_path(&editor.name));
        let (key, path) = self.node_draft_key(&editor.name, &path);
        let conflict = self
            .node_drafts
            .get(&key)
            .is_some_and(|draft| draft.conflict);
        let observed_disk = self
            .node_drafts
            .get(&key)
            .and_then(|draft| draft.observed_disk.clone());
        self.node_drafts.insert(
            key,
            drafts::Draft {
                path,
                editor,
                conflict,
                observed_disk,
            },
        );
    }
    pub fn remember_routing_draft(&mut self) {
        let Some(editor) = self.rule_editor.clone() else {
            return;
        };
        let (key, path) = self.routing_draft_key(&editor.name);
        let conflict = self
            .routing_drafts
            .get(&key)
            .is_some_and(|draft| draft.conflict);
        let observed_disk = self
            .routing_drafts
            .get(&key)
            .and_then(|draft| draft.observed_disk.clone());
        self.routing_drafts.insert(
            key,
            drafts::Draft {
                path,
                editor,
                conflict,
                observed_disk,
            },
        );
    }
    pub fn remember_draft(&mut self) {
        if let Some(editor) = self.editor.clone() {
            let (key, path) = self.draft_key(&editor.name);
            let conflict = self.drafts.get(&key).is_some_and(|draft| draft.conflict);
            let observed_disk = self
                .drafts
                .get(&key)
                .and_then(|draft| draft.observed_disk.clone());
            self.drafts.insert(
                key,
                drafts::Draft {
                    path,
                    editor,
                    conflict,
                    observed_disk,
                },
            );
        }
        self.remember_node_draft();
        self.remember_routing_draft();
    }
    pub fn ensure_node_editor(&mut self) -> Input {
        if self.page != crate::client::navigation::PROXIES {
            return Input::Idle;
        }
        let Some(core) = self.active_core().cloned() else {
            self.remember_node_draft();
            self.node_editor = None;
            self.node_sources.clear();
            self.node_sources_instance = None;
            self.active_node_source = None;
            return Input::Idle;
        };
        let instance_changed =
            self.node_sources_instance.as_deref() != Some(core.instance.name.as_str());
        if instance_changed {
            self.remember_node_draft();
            self.node_editor = None;
            self.node_sources.clear();
            self.active_node_source = None;
            self.node_sources_instance = Some(core.instance.name.clone());
            return Input::Run(
                Action::ReadNodes {
                    name: core.instance.name,
                    path: None,
                },
                None,
            );
        }
        if self.node_editor.as_ref().is_some_and(|editor| {
            editor.name == core.instance.name
                && (self.active_node_source.is_none()
                    || editor.source_path == self.active_node_source)
        }) {
            return Input::Idle;
        }
        self.remember_node_draft();
        self.node_editor = None;
        Input::Run(
            Action::ReadNodes {
                name: core.instance.name,
                path: self.active_node_source.clone(),
            },
            None,
        )
    }
    pub fn switch_node_source(&mut self, path: PathBuf) -> Input {
        let Some(core) = self.active_core().cloned() else {
            return Input::Idle;
        };
        if self
            .node_editor
            .as_ref()
            .is_some_and(|e| e.name == core.instance.name && e.source_path.as_ref() == Some(&path))
        {
            return Input::Idle;
        }
        self.remember_node_draft();
        self.active_node_source = Some(path.clone());
        let (key, _) = self.node_draft_key(&core.instance.name, &path);
        if let Some(draft) = self.node_drafts.get(&key).cloned() {
            if draft.editor.is_dirty() || draft.conflict {
                self.node_editor = Some(draft.editor);
                self.sync_editor_tags();
                self.apply_pending_search();
                return Input::Idle;
            }
        }
        self.node_editor = None;
        Input::Run(
            Action::ReadNodes {
                name: core.instance.name,
                path: Some(path),
            },
            None,
        )
    }
    pub fn cycle_node_source(&mut self, delta: isize) -> Input {
        if self.node_sources.len() <= 1 {
            return Input::Idle;
        }
        let current = self
            .active_node_source
            .as_ref()
            .and_then(|active| self.node_sources.iter().position(|s| &s.path == active))
            .unwrap_or(0) as isize;
        let len = self.node_sources.len() as isize;
        let next = (current + delta).rem_euclid(len) as usize;
        let path = self.node_sources[next].path.clone();
        self.switch_node_source(path)
    }
    pub fn active_node_source_info(&self) -> Option<&crate::client::protocol::NodeSourceInfo> {
        let active = self.active_node_source.as_ref()?;
        self.node_sources.iter().find(|source| &source.path == active)
    }
    pub fn node_source_status(
        &self,
        source: &crate::client::protocol::NodeSourceInfo,
    ) -> (bool, usize) {
        let Some(core) = self.active_core() else {
            return (false, source.outbound_count);
        };
        if let Some(editor) = self
            .node_editor
            .as_ref()
            .filter(|e| e.name == core.instance.name && e.source_path.as_ref() == Some(&source.path))
        {
            let (key, _) = self.node_draft_key(&editor.name, &source.path);
            let conflict = self.node_drafts.get(&key).is_some_and(|d| d.conflict);
            let count = editor
                .document()
                .ok()
                .map(|doc| crate::app::edit::doc_outbound_tags(&doc).len())
                .unwrap_or(source.outbound_count);
            return (editor.is_dirty() || conflict, count);
        }
        let (key, _) = self.node_draft_key(&core.instance.name, &source.path);
        if let Some(draft) = self.node_drafts.get(&key) {
            let count = draft
                .editor
                .document()
                .ok()
                .map(|doc| crate::app::edit::doc_outbound_tags(&doc).len())
                .unwrap_or(source.outbound_count);
            return (draft.editor.is_dirty() || draft.conflict, count);
        }
        (false, source.outbound_count)
    }
    pub fn has_dirty_nodes(&self) -> bool {
        self.node_editor.as_ref().is_some_and(Editor::is_dirty)
            || self
                .node_drafts
                .values()
                .any(|draft| draft.editor.is_dirty() || draft.conflict)
    }
    pub fn sync_editor_tags(&mut self) {
        let Some(core_name) = self.active_core().map(|row| row.instance.name.clone()) else {
            return;
        };
        #[allow(clippy::type_complexity)]
        let mut live_tags: Vec<(&str, Option<PathBuf>, Vec<String>, Vec<String>)> = Vec::new();
        let collect_tags = |kind: &str, editor: &Editor| -> (Vec<String>, Vec<String>) {
            let orig_tags = match kind {
                "config" => editor
                    .original
                    .parse::<toml_edit::DocumentMut>()
                    .ok()
                    .map(|doc| crate::app::edit::doc_outbound_tags(&doc))
                    .unwrap_or_default(),
                _ => crate::app::Document::parse_nodes(&editor.original)
                    .ok()
                    .map(|nodes| {
                        nodes
                            .outbounds
                            .into_iter()
                            .map(|n| n.tag().to_owned())
                            .collect()
                    })
                    .unwrap_or_default(),
            };
            let current_tags = editor
                .document()
                .ok()
                .map(|doc| crate::app::edit::doc_outbound_tags(&doc))
                .unwrap_or_default();
            (orig_tags, current_tags)
        };
        if let Some(editor) = self.editor.as_ref().filter(|e| e.name == core_name) {
            let (orig, cur) = collect_tags("config", editor);
            live_tags.push(("config", editor.source_path.clone(), orig, cur));
        }
        if let Some(editor) = self.node_editor.as_ref().filter(|e| e.name == core_name) {
            let (orig, cur) = collect_tags("nodes", editor);
            live_tags.push(("nodes", editor.source_path.clone(), orig, cur));
        }
        for draft in self.node_drafts.values() {
            if draft.editor.name != core_name {
                continue;
            }
            let same_as_active = self.node_editor.as_ref().is_some_and(|active| {
                active.name == draft.editor.name && active.source_path == draft.editor.source_path
            });
            if !same_as_active {
                let (orig, cur) = collect_tags("nodes_draft", &draft.editor);
                live_tags.push(("nodes_draft", draft.editor.source_path.clone(), orig, cur));
            }
        }
        let mut base = self
            .cached_node_tags
            .get(&core_name)
            .cloned()
            .unwrap_or_default();
        for (_, _, orig_tags, _) in &live_tags {
            for tag in orig_tags {
                if let Some(pos) = base.iter().position(|t| t == tag) {
                    base.remove(pos);
                }
            }
        }
        let build_other_for = |skip_kind: &str, skip_path: Option<&PathBuf>| -> Vec<String> {
            let mut tags = base.clone();
            for (kind, path, _, cur_tags) in &live_tags {
                if *kind == skip_kind && path.as_ref() == skip_path {
                    continue;
                }
                for tag in cur_tags {
                    if !tags.contains(tag) {
                        tags.push(tag.clone());
                    }
                }
            }
            tags
        };
        let sub_nodes = self
            .cached_subscription_nodes
            .get(&core_name)
            .cloned()
            .unwrap_or_default();
        if let Some(editor) = self.editor.as_mut().filter(|e| e.name == core_name) {
            let other = build_other_for("config", editor.source_path.as_ref());
            let mut all = other.clone();
            if let Ok(doc) = editor.document() {
                for tag in crate::app::edit::doc_outbound_tags(&doc) {
                    if !all.contains(&tag) {
                        all.push(tag);
                    }
                }
            }
            editor.set_other_node_tags(other);
            editor.set_node_tags(all);
            editor.set_subscription_nodes(sub_nodes.clone());
        }
        if let Some(editor) = self.node_editor.as_mut().filter(|e| e.name == core_name) {
            let path = editor.source_path.clone();
            let other = build_other_for("nodes", path.as_ref());
            let mut all = other.clone();
            if let Ok(doc) = editor.document() {
                for tag in crate::app::edit::doc_outbound_tags(&doc) {
                    if !all.contains(&tag) {
                        all.push(tag);
                    }
                }
            }
            editor.set_other_node_tags(other);
            editor.set_node_tags(all);
            editor.set_subscription_nodes(sub_nodes.clone());
        }
        if let Some(editor) = self.rule_editor.as_mut().filter(|e| e.name == core_name) {
            let other = build_other_for("routing", None);
            editor.set_other_node_tags(other.clone());
            editor.set_node_tags(other);
            editor.set_subscription_nodes(sub_nodes);
        }
    }
    pub fn ensure_rule_editor(&mut self) -> Input {
        if self.page != crate::client::navigation::RULES {
            return Input::Idle;
        }
        let Some(core) = self.active_core().cloned() else {
            self.remember_routing_draft();
            self.rule_editor = None;
            return Input::Idle;
        };
        if self
            .rule_editor
            .as_ref()
            .is_some_and(|editor| editor.name == core.instance.name)
        {
            return Input::Idle;
        }
        self.remember_routing_draft();
        self.rule_editor = None;
        Input::Run(Action::ReadRouting(core.instance.name), None)
    }
    pub fn suspend_editor(&mut self) {
        if self.editor.is_some() {
            let dirty = self.editor.as_ref().is_some_and(|editor| {
                let (key, _) = self.draft_key(&editor.name);
                editor.is_dirty() || self.drafts.get(&key).is_some_and(|draft| draft.conflict)
            });
            self.remember_draft();
            self.editor = None;
            self.editor_error = None;
            if dirty {
                self.message = t("Draft retained · reopen the configuration to continue").into();
            }
        }
    }
    pub fn discard_current_draft(&mut self) -> Option<Action> {
        self.clear_editor_error();
        if let Some(editor) = self.editor.take() {
            let (key, _) = self.draft_key(&editor.name);
            self.drafts.remove(&key);
            self.overlays.ready_editors.remove(&editor.name);
            self.sync_editor_tags();
            return None;
        }
        if self.editing_nodes() {
            if let Some(editor) = self.node_editor.take() {
                let path = editor
                    .source_path
                    .clone()
                    .unwrap_or_else(|| self.default_nodes_path(&editor.name));
                let (key, _) = self.node_draft_key(&editor.name, &path);
                self.node_drafts.remove(&key);
                self.sync_editor_tags();
                return Some(Action::ReadNodes {
                    name: editor.name,
                    path: Some(path),
                });
            }
        }
        if self.editing_routing() {
            if let Some(editor) = self.rule_editor.take() {
                let (key, _) = self.routing_draft_key(&editor.name);
                self.routing_drafts.remove(&key);
                return Some(Action::ReadRouting(editor.name));
            }
        }
        None
    }
    pub fn active_core(&self) -> Option<&Row> {
        if let Some(name) = &self.active_profile {
            self.rows.iter().find(|r| &r.instance.name == name)
        } else {
            self.rows.first()
        }
    }
    pub fn apply_pending_search(&mut self) {
        if !self.overlays.search_on_open || !self.active_editor().is_some_and(Editor::browsing) {
            return;
        }
        self.overlays.search_on_open = false;
        if let Some(editor) = self.active_editor_mut() {
            editor.begin_search();
        }
    }
}

impl Client {
    pub fn with_notify(mut self, notify: std::sync::Arc<tokio::sync::Notify>) -> Self {
        self.notify = notify;
        self
    }
    pub fn reset_runtime_identity(&mut self) {
        self.runtime.pending_proxy_selection = None;
        self.live_state.reset_runtime();
        self.dns_state = Default::default();
        self.activity.clear_inspection();
        self.runtime.instance.clear();
        self.runtime.snapshot = None;
        self.runtime.telemetry = None;
        self.runtime.process_metrics = None;
        self.runtime.sampled_at_ms = 0;
        self.runtime.baseline = None;
        self.runtime.rates_valid = false;
        self.runtime.received = None;
        self.runtime.sample = Instant::now();
        self.runtime.error.clear();
        self.runtime.history = Default::default();
        self.runtime.rates = [0; 2];
        self.runtime.direct_rates = [0; 2];
        self.runtime.dual_exit = None;
    }
    pub fn runtime_disconnected(&mut self, error: String) {
        self.runtime.rates_valid = false;
        self.runtime.baseline = None;
        self.runtime.error = error;
    }
    pub fn accept_runtime(&mut self, name: String, snapshot: astra_model::runtime::Snapshot) {
        self.accept_runtime_view(
            name,
            astra_model::runtime::RuntimeView {
                snapshot,
                telemetry: None,
            },
        );
    }
    pub fn accept_telemetry_frame(
        &mut self,
        name: String,
        frame: astra_model::runtime::TelemetryFrame,
    ) {
        self.runtime.process_metrics = Some(frame.process);
        self.runtime.sampled_at_ms = frame.sampled_at_ms;
        self.runtime.rates = [frame.upload_bps, frame.download_bps];
        self.runtime.rates_valid = true;
        self.record_runtime_rates();
        self.apply_runtime_view(name, frame.view, false);
    }
    pub fn accept_runtime_view(&mut self, name: String, view: astra_model::runtime::RuntimeView) {
        self.apply_runtime_view(name, view, true);
    }
    fn apply_runtime_view(
        &mut self,
        name: String,
        view: astra_model::runtime::RuntimeView,
        compute_rates: bool,
    ) {
        use astra_model::runtime::{Coverage, RuntimeView};
        let RuntimeView {
            snapshot,
            telemetry,
        } = view;
        let identity_changed = self.runtime.instance != name
            || self
                .runtime
                .snapshot
                .as_ref()
                .is_some_and(|old| old.pid != snapshot.pid)
            || telemetry
                .as_ref()
                .zip(self.runtime.telemetry.as_ref())
                .is_some_and(|(new, old)| new.host_boot_id != old.host_boot_id);
        if identity_changed {
            if self.runtime.snapshot.is_some() && self.runtime.instance == name {
                self.message =
                    t("Host restarted; previous connection targets and paused data were cleared")
                        .into();
                self.tasks.notice_message(&self.message);
            }
            let saved_process = (!compute_rates).then_some(self.runtime.process_metrics).flatten();
            let saved_rates = if !compute_rates {
                Some(self.runtime.rates)
            } else {
                None
            };
            self.reset_runtime_identity();
            if let Some(process) = saved_process {
                self.runtime.process_metrics = Some(process);
            }
            if let Some(rates) = saved_rates {
                self.runtime.rates = rates;
                self.runtime.rates_valid = true;
                self.record_runtime_rates();
            }
        }
        // An immediate command result is not a sample from the host clock.
        if telemetry.is_none() && self.runtime.telemetry.is_some() && !identity_changed {
            self.reconcile_proxy_selection(&name, &snapshot);
            self.track_new_connections(&snapshot);
            self.runtime.instance = name;
            self.runtime.snapshot = Some(snapshot);
            self.sync_connection_selection();
            return;
        }
        if let Some(meta) = telemetry {
            if self
                .runtime
                .baseline
                .as_ref()
                .is_some_and(|(_, old)| meta.sample_sequence < old.sample_sequence)
            {
                return;
            }
            let valid = meta.coverage == Coverage::Complete && meta.sample_age_ms <= 3000;
            if compute_rates {
                let fresh = self
                    .runtime
                    .baseline
                    .as_ref()
                    .is_none_or(|(_, old)| old.sample_sequence != meta.sample_sequence);
                if fresh {
                    self.runtime.rates_valid = false;
                    let previous = self
                        .runtime
                        .baseline
                        .as_ref()
                        .filter(|(_, old)| {
                            old.host_boot_id == meta.host_boot_id
                                && old.coverage == Coverage::Complete
                        })
                        .cloned();
                    if let Some((old, old_meta)) = previous.filter(|_| valid) {
                        let elapsed = meta
                            .sample_elapsed_ms
                            .saturating_sub(old_meta.sample_elapsed_ms)
                            as f64
                            / 1000.0;
                        if elapsed > 0.0 {
                            self.set_runtime_rates(&old, &snapshot, elapsed);
                            self.runtime.rates_valid = true;
                            self.record_runtime_rates();
                        }
                    }
                    self.runtime.baseline = Some((snapshot.clone(), meta.clone()));
                }
                if !valid {
                    self.runtime.rates_valid = false;
                }
            } else {
                self.runtime.baseline = Some((snapshot.clone(), meta.clone()));
            }
            self.runtime.telemetry = Some(meta);
        } else if compute_rates {
            self.accept_legacy_rates(&name, &snapshot);
        }
        self.runtime.received = Some(Instant::now());
        self.runtime.sample = Instant::now();
        self.reconcile_proxy_selection(&name, &snapshot);
        self.track_new_connections(&snapshot);
        self.runtime.instance = name;
        self.runtime.snapshot = Some(snapshot);
        self.live_state.group_selection = self
            .live_state
            .group_selection
            .min(self.live().map_or(0, |s| s.groups.len().saturating_sub(1)));
        if self.live_state.selected.is_none() && self.live_state.selected_target.is_none() {
            self.select_connection(0);
        }
        self.sync_connection_selection();
        self.runtime.error.clear();
    }
    pub fn runtime_rates_available(&self) -> bool {
        self.runtime.snapshot.is_some()
            && self.runtime.rates_valid
            && self.runtime.error.is_empty()
            && self
                .runtime
                .received
                .is_some_and(|at| at.elapsed() <= std::time::Duration::from_secs(3))
            && self.runtime.telemetry.as_ref().is_none_or(|meta| {
                meta.sample_age_ms.saturating_add(
                    self.runtime
                        .received
                        .map_or(0, |at| at.elapsed().as_millis() as u64),
                ) <= 3000
            })
    }
    pub fn set_runtime_rates(
        &mut self,
        old: &astra_model::runtime::Snapshot,
        snapshot: &astra_model::runtime::Snapshot,
        elapsed: f64,
    ) {
        self.runtime.rates = [
            (snapshot.proxy_upload.saturating_sub(old.proxy_upload) as f64 / elapsed) as u64,
            (snapshot.proxy_download.saturating_sub(old.proxy_download) as f64 / elapsed) as u64,
        ];
        self.runtime.direct_rates = [
            (snapshot
                .upload
                .saturating_sub(snapshot.proxy_upload)
                .saturating_sub(old.upload.saturating_sub(old.proxy_upload)) as f64
                / elapsed) as u64,
            (snapshot
                .download
                .saturating_sub(snapshot.proxy_download)
                .saturating_sub(old.download.saturating_sub(old.proxy_download))
                as f64
                / elapsed) as u64,
        ];
    }
    pub fn record_runtime_rates(&mut self) {
        for index in 0..2 {
            self.runtime.history[index].push_back(self.runtime.rates[index]);
            while self.runtime.history[index].len() > SPARKLINE_SAMPLES {
                self.runtime.history[index].pop_front();
            }
        }
    }
    pub fn accept_legacy_rates(&mut self, name: &str, snapshot: &astra_model::runtime::Snapshot) {
        let previous = self
            .runtime
            .snapshot
            .as_ref()
            .filter(|old| name == self.runtime.instance && old.pid == snapshot.pid);
        let elapsed = self.runtime.sample.elapsed().as_secs_f64();
        self.runtime.direct_rates = if let Some(old) = previous {
            if elapsed > 0.1 {
                [
                    (snapshot
                        .upload
                        .saturating_sub(snapshot.proxy_upload)
                        .saturating_sub(old.upload.saturating_sub(old.proxy_upload))
                        as f64
                        / elapsed) as u64,
                    (snapshot
                        .download
                        .saturating_sub(snapshot.proxy_download)
                        .saturating_sub(old.download.saturating_sub(old.proxy_download))
                        as f64
                        / elapsed) as u64,
                ]
            } else {
                self.runtime.direct_rates
            }
        } else {
            self.runtime.history = Default::default();
            [0, 0]
        };
        self.runtime.rates = if let Some(old) = previous {
            if elapsed > 0.1 {
                [
                    (snapshot.proxy_upload.saturating_sub(old.proxy_upload) as f64 / elapsed)
                        as u64,
                    (snapshot.proxy_download.saturating_sub(old.proxy_download) as f64 / elapsed)
                        as u64,
                ]
            } else {
                self.runtime.rates
            }
        } else {
            self.runtime.history = Default::default();
            [0, 0]
        };
        for index in 0..2 {
            self.runtime.history[index].push_back(self.runtime.rates[index]);
            while self.runtime.history[index].len() > SPARKLINE_SAMPLES {
                self.runtime.history[index].pop_front();
            }
        }
        self.runtime.sample = Instant::now();
        self.runtime.rates_valid = previous.is_some();
    }
}

impl Client {
    fn restart_target(&self) -> Option<&Row> {
        if self.page == crate::client::navigation::PROFILES {
            self.selected()
        } else {
            self.active_core().or_else(|| self.selected())
        }
    }
    pub fn command_available(&self, id: Id) -> Option<&'static str> {
        let scope = SPECS
            .iter()
            .find(|spec| spec.id == id)
            .map_or(Scope::Global, |spec| spec.scope);
        if scope == Scope::Editor && self.active_editor().is_none() {
            return Some("Open a configuration first");
        }
        if scope == Scope::Live
            && !matches!(
                self.page,
                crate::client::navigation::OVERVIEW
                    | crate::client::navigation::PROXIES
                    | crate::client::navigation::CONNECTIONS
                    | crate::client::navigation::DNS
                    | crate::client::navigation::MONITOR
            )
        {
            return Some("Open a live view first");
        }
        match id {
            Id::CopyTerminal if self.prompt.is_some() => {
                Some("Finish or cancel the current prompt first")
            }
            Id::CopyTerminal if self.terminal_export_profile().is_none() => Some("No profile yet"),
            Id::Restart if self.restart_target().is_none() => Some("No profile yet"),
            Id::ReadExternal | Id::Import
                if self
                    .active_editor()
                    .is_some_and(|editor| !editor.browsing()) =>
            {
                Some("Confirm or cancel the field before importing changes")
            }
            Id::OverwriteConflict
                if !self.active_editor().is_some_and(|editor| match editor.scope {
                    EditorScope::Config => {
                        let (key, _) = self.draft_key(&editor.name);
                        self.drafts
                            .get(&key)
                            .is_some_and(|draft| draft.conflict && draft.observed_disk.is_some())
                    }
                    EditorScope::Nodes => {
                        let path = editor
                            .source_path
                            .clone()
                            .unwrap_or_else(|| self.default_nodes_path(&editor.name));
                        let (key, _) = self.node_draft_key(&editor.name, &path);
                        self.node_drafts
                            .get(&key)
                            .is_some_and(|draft| draft.conflict && draft.observed_disk.is_some())
                    }
                    EditorScope::Routing => {
                        let (key, _) = self.routing_draft_key(&editor.name);
                        self.routing_drafts
                            .get(&key)
                            .is_some_and(|draft| draft.conflict && draft.observed_disk.is_some())
                    }
                }) =>
            {
                Some("No external conflict on current draft")
            }
            _ => None,
        }
    }
    pub fn terminal_export_profile(&self) -> Option<&Row> {
        if self.page == crate::client::navigation::PROFILES {
            self.selected().or_else(|| self.active_core())
        } else {
            self.active_core()
        }
    }
}

impl Client {
    pub fn prepare_external(
        &mut self,
        home: &std::path::Path,
    ) -> Result<(crate::client::external_editor::Draft, PathBuf)> {
        let editor = self
            .active_editor_mut()
            .context(t("Open a configuration first"))?;
        let text = editor.prepare_save()?;
        let name = editor.name.clone();
        let scope = editor.scope;
        if let Some(previous) = &self.external_draft {
            if previous.name == name
                && previous.scope == scope
                && previous.editor_base() != text
                && previous.path.is_file()
            {
                anyhow::ensure!(
                    previous.read()? == previous.base,
                    "{}: {}",
                    t("TUI draft changed; external file is kept for manual import"),
                    previous.path.display()
                );
            }
        }
        let draft = match &self.external_draft {
            Some(draft)
                if draft.name == name
                    && draft.scope == scope
                    && draft.editor_base() == text
                    && draft.path.is_file() =>
            {
                draft.clone()
            }
            _ => crate::client::external_editor::Draft::create_scoped(
                home,
                name.clone(),
                scope,
                text,
            )?,
        };
        self.external_draft = Some(draft.clone());
        self.message = tr!(
            "External draft: {} · F2 → Read external draft · Ctrl-S save",
            draft.path.display()
        );
        let directory = self
            .rows
            .iter()
            .find(|row| row.instance.name == name)
            .and_then(|row| row.instance.config.parent())
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(working_dir);
        Ok((draft, directory))
    }
    pub fn read_external(&mut self) -> Result<()> {
        let draft = self
            .external_draft
            .clone()
            .context(t("No external draft; use F2 → Open external editor"))?;
        let text = draft.read()?;
        let editor = self
            .active_editor_mut()
            .context(t("Open a configuration first"))?;
        anyhow::ensure!(
            editor.name == draft.name && editor.scope == draft.scope,
            t("External draft belongs to another instance")
        );
        let current = editor.text();
        anyhow::ensure!(
            current == draft.editor_base() || current == text,
            t("TUI draft changed; external file is kept for manual import")
        );
        let path = draft.path.clone();
        if current != text && text != draft.base {
            editor.import(text.clone())?;
        }
        let effective = editor.text();
        let draft = self.external_draft.as_mut().unwrap();
        draft.migrated_base = (effective != text).then_some(effective);
        draft.base = text;
        self.message = tr!(
            "External draft: {} · F2 → Read external draft · Ctrl-S save",
            path.display()
        );
        Ok(())
    }
    pub fn prepare_overwrite_save(
        &mut self,
        scope: EditorScope,
        path: Option<PathBuf>,
    ) -> Result<Action> {
        match scope {
            EditorScope::Routing => {
                let name = self
                    .rule_editor
                    .as_ref()
                    .context(t("Open a configuration first"))?
                    .name
                    .clone();
                let (key, _) = self.routing_draft_key(&name);
                if let Some(observed_disk) = self
                    .routing_drafts
                    .get_mut(&key)
                    .and_then(|draft| draft.observed_disk.take())
                {
                    if let Some(draft) = self.routing_drafts.get_mut(&key) {
                        draft.conflict = false;
                        draft.editor.set_original(observed_disk.clone());
                    }
                    if let Some(editor) = self.rule_editor.as_mut() {
                        editor.set_original(observed_disk);
                    }
                }
                let editor = self
                    .rule_editor
                    .as_mut()
                    .context(t("Open a configuration first"))?;
                let text = editor.prepare_save()?;
                Ok(Action::SaveRouting {
                    name: editor.name.clone(),
                    original: editor.original.clone(),
                    text,
                })
            }
            EditorScope::Nodes => {
                let name = self
                    .node_editor
                    .as_ref()
                    .context(t("Open a configuration first"))?
                    .name
                    .clone();
                let source_path = path
                    .or_else(|| self.node_editor.as_ref().and_then(|e| e.source_path.clone()))
                    .unwrap_or_else(|| self.default_nodes_path(&name));
                let (key, _) = self.node_draft_key(&name, &source_path);
                if let Some(observed_disk) = self
                    .node_drafts
                    .get_mut(&key)
                    .and_then(|draft| draft.observed_disk.take())
                {
                    if let Some(draft) = self.node_drafts.get_mut(&key) {
                        draft.conflict = false;
                        draft.editor.set_original(observed_disk.clone());
                    }
                    if let Some(editor) = self.node_editor.as_mut() {
                        if editor.source_path.as_ref() == Some(&source_path) {
                            editor.set_original(observed_disk);
                        }
                    }
                }
                let editor = self
                    .node_editor
                    .as_mut()
                    .context(t("Open a configuration first"))?;
                let text = editor.prepare_save()?;
                Ok(Action::SaveNodes {
                    name: editor.name.clone(),
                    path: Some(editor.source_path.clone().unwrap_or(source_path)),
                    original: editor.original_for_save(),
                    text,
                })
            }
            EditorScope::Config => {
                let name = self
                    .editor
                    .as_ref()
                    .context(t("Open a configuration first"))?
                    .name
                    .clone();
                let (key, _) = self.draft_key(&name);
                if let Some(observed_disk) = self
                    .drafts
                    .get_mut(&key)
                    .and_then(|draft| draft.observed_disk.take())
                {
                    if let Some(draft) = self.drafts.get_mut(&key) {
                        draft.conflict = false;
                        draft.editor.set_original(observed_disk.clone());
                    }
                    if let Some(editor) = self.editor.as_mut() {
                        editor.set_original(observed_disk);
                    }
                }
                let editor = self
                    .editor
                    .as_mut()
                    .context(t("Open a configuration first"))?;
                let text = editor.prepare_save()?;
                Ok(Action::Save {
                    name: editor.name.clone(),
                    original: editor.original.clone(),
                    text,
                })
            }
        }
    }
    pub fn prompt(&mut self, prompt: Prompt) {
        self.overlays.confirmation_accept = false;
        self.prompt_error = None;
        self.input = match &prompt {
            Prompt::Config(name) => self
                .rows
                .iter()
                .find(|row| &row.instance.name == name)
                .map(|row| row.instance.config.to_string_lossy().into_owned())
                .unwrap_or_default(),
            Prompt::Clone(name) => self
                .rows
                .iter()
                .find(|row| &row.instance.name == name)
                .map(|row| {
                    let source = &row.instance.config;
                    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
                    let mut target = source.with_file_name(format!("{stem}-copy.toml"));
                    for index in 2..=100 {
                        if !target.exists() {
                            break;
                        }
                        target = source.with_file_name(format!("{stem}-copy-{index}.toml"));
                    }
                    target.to_string_lossy().into_owned()
                })
                .unwrap_or_default(),
            Prompt::ExportNode { share, .. } => {
                let dir = astra_platform::platform::documents_dir().unwrap_or_else(|_| working_dir());
                self.working_dir = dir.clone();
                dir.join(if *share { "nodes.txt" } else { "nodes.toml" })
                    .to_string_lossy()
                    .into_owned()
            }
            Prompt::ExportConfig { .. }
            | Prompt::ExportRule { .. }
            | Prompt::ExportTerminal { .. } => String::new(),
            Prompt::Find(page) => self.searches.get(page).cloned().unwrap_or_default(),
            _ => String::new(),
        };
        self.overlays.prefilled_input = !self.input.is_empty();
        self.input_cursor = self.input.chars().count();
        self.prompt = Some(prompt);
    }
    pub fn paste_prompt(&mut self, text: &str) {
        match &self.prompt {
            Some(Prompt::ExportNodeDestination { .. }) => return,
            Some(Prompt::ImportNodeSelection { .. }) => {
                self.append_node_import_paste(text);
                return;
            }
            _ => {}
        }
        if self.overlays.prefilled_input {
            self.input.clear();
            self.input_cursor = 0;
            self.overlays.prefilled_input = false;
        }
        self.prompt_error = None;
        let normalized = if text.contains('\r') {
            text.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            text.to_owned()
        };
        let is_share_input = astra_convert::share::is_share(&normalized)
            || (!self.input.is_empty() && astra_convert::share::is_share(&self.input));
        let multiline = match self.prompt {
            Some(Prompt::ImportNode(_)) => true,
            Some(Prompt::Import) => {
                is_share_input
                    || self.input.contains('\n')
                    || normalized.trim().contains('\n')
            }
            Some(Prompt::AttachNodeFile) => is_share_input,
            _ => false,
        };
        let inserted: String = normalized
            .chars()
            .filter(|character| {
                !character.is_control() || (multiline && matches!(*character, '\n' | '\t'))
            })
            .collect();
        let byte = self.prompt_byte();
        let prefix = if multiline
            && !inserted.is_empty()
            && !self.input.is_empty()
            && !self.input[..byte].ends_with('\n')
            && !inserted.starts_with('\n')
        {
            "\n"
        } else {
            ""
        };
        if !prefix.is_empty() {
            self.input.insert_str(byte, prefix);
            self.input_cursor += 1;
        }
        let byte = self.prompt_byte();
        self.input.insert_str(byte, &inserted);
        self.input_cursor += inserted.chars().count();
    }
    pub fn prompt_byte(&self) -> usize {
        self.input
            .char_indices()
            .nth(self.input_cursor)
            .map_or(self.input.len(), |(index, _)| index)
    }
}

/// Model decisions are shared; window/overlay presentation is returned to the frontend.
#[derive(Clone)]
pub enum Input {
    Idle,
    Quit,
    Run(Action, Option<Box<(Prompt, String)>>),
    ExternalEditor,
    Frontend(Id),
}
impl Client {
    pub fn run_command(&mut self, id: Id) -> Input {
        if let Some(reason) = self.command_available(id) {
            self.message = t(reason).into();
            return Input::Idle;
        }
        match id {
            Id::Save => {
                self.clear_editor_error();
                let editor = self
                    .active_editor_mut()
                    .expect("availability checks active editor");
                let scope = editor.scope;
                let source_path = editor.source_path.clone();
                let original_for_save = editor.original_for_save();
                let original = editor.original.clone();
                let name = editor.name.clone();
                match editor.prepare_save() {
                    Ok(text) => Input::Run(
                        match scope {
                            EditorScope::Routing => Action::SaveRouting {
                                name,
                                original,
                                text,
                            },
                            EditorScope::Nodes => Action::SaveNodes {
                                name: name.clone(),
                                path: Some(
                                    source_path.unwrap_or_else(|| self.default_nodes_path(&name)),
                                ),
                                original: original_for_save,
                                text,
                            },
                            EditorScope::Config => Action::Save {
                                name,
                                original,
                                text,
                            },
                        },
                        None,
                    ),
                    Err(error) => {
                        self.pending_connect = None;
                        self.notify_error(format!("{error:#}"));
                        Input::Idle
                    }
                }
            }
            Id::Undo => {
                if let Some(editor) = self.active_editor_mut().filter(|editor| editor.browsing()) {
                    if editor.is_dirty() {
                        if let Err(error) = editor.restore(false) {
                            self.notify_error(format!("{error:#}"));
                        }
                        return Input::Idle;
                    }
                }
                self.ctrl_z_rollback()
            }
            Id::Redo => {
                if let Some(editor) = self.active_editor_mut().filter(|editor| editor.browsing()) {
                    if let Err(error) = editor.restore(true) {
                        self.notify_error(format!("{error:#}"));
                    }
                }
                Input::Idle
            }
            Id::TransientUndo => self.trigger_transient_undo(),
            Id::History => self.open_history_picker(),
            Id::Quit => {
                self.remember_draft();
                Input::Quit
            }
            Id::Restart => {
                if self.page == crate::client::navigation::PROFILES {
                    self.operation(Operation::Restart)
                } else {
                    self.active_operation(Operation::Restart)
                }
            }
            Id::CreateCore => {
                self.prompt(Prompt::AddName);
                Input::Idle
            }
            Id::Shutdown => {
                self.prompt(Prompt::Shutdown);
                Input::Idle
            }
            Id::Import => {
                self.prompt(Prompt::Import);
                Input::Idle
            }
            Id::Discard => {
                self.prompt(Prompt::Discard);
                Input::Idle
            }
            Id::OverwriteConflict => {
                let Some((scope, path)) = self.active_scope_and_path() else {
                    return Input::Idle;
                };
                match self.prepare_overwrite_save(scope, path) {
                    Ok(action) => Input::Run(action, None),
                    Err(error) => {
                        self.notify_error(format!("{error:#}"));
                        Input::Idle
                    }
                }
            }
            Id::ExternalEditor => Input::ExternalEditor,
            Id::ReadExternal => {
                if let Err(error) = self.read_external() {
                    self.notify_error(format!("{error:#}"));
                }
                Input::Idle
            }
            Id::CopyTerminal => self.copy_terminal_commands(),
            Id::Search => self.search_current(),
            Id::NextMatch | Id::PreviousMatch => self.find_next(id == Id::PreviousMatch),
            Id::ConnectDirect => {
                self.prompt(Prompt::DirectCoreSocket);
                Input::Idle
            }
            Id::Pause => {
                if self.page == crate::client::navigation::DNS {
                    self.toggle_dns_pause();
                    return Input::Idle;
                }
                if self.page == crate::client::navigation::MONITOR {
                    if let Some(mon) = &mut self.overlays.monitor {
                        mon.paused = !mon.paused;
                    }
                    return Input::Idle;
                }
                if let Some(viewer) = &mut self.viewer {
                    viewer.toggle_pause();
                    Input::Idle
                } else {
                    self.toggle_live_pause()
                }
            }
            Id::MotionFull | Id::MotionReduced | Id::MotionOff => {
                let mode = match id {
                    Id::MotionFull => crate::client::preferences::MotionMode::Normal,
                    Id::MotionReduced => crate::client::preferences::MotionMode::Reduced,
                    _ => crate::client::preferences::MotionMode::Off,
                };
                self.change_preferences(|p| p.motion = mode);
                Input::Idle
            }
            Id::Settings => self.navigate(crate::client::navigation::SETTINGS),
            Id::Palette | Id::Help | Id::Tasks | Id::Logs | Id::Monitor => Input::Frontend(id),
        }
    }
}

#[cfg(test)]
#[path = "test/state_runtime_test.rs"]
mod runtime_tests;
#[cfg(test)]
#[path = "test/stage2_engine_test.rs"]
mod stage2_engine_tests;
