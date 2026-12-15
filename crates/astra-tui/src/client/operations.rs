//! Background requests carry explicit input and typed results, never another UI.
use crate::client::{
    core_link, drafts,
    editor::{Editor, EditorScope},
    i18n::t,
    logs,
    protocol::*,
    state::*,
    tr,
};
use anyhow::{Context, Result};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
};

pub struct OperationInput {
    notify: std::sync::Arc<tokio::sync::Notify>,
    rows: Vec<Row>,
    details: HashMap<String, InstanceDetails>,
    drafts: HashMap<String, drafts::Draft>,
    node_drafts: HashMap<String, drafts::Draft>,
    routing_drafts: HashMap<String, drafts::Draft>,
    metadata_name: Option<String>,
    active_node_source: Option<PathBuf>,
    log_settings: HashMap<String, logs::Settings>,
    state_dir: PathBuf,
}
impl OperationInput {
    pub fn with_notify(mut self, notify: std::sync::Arc<tokio::sync::Notify>) -> Self {
        self.notify = notify;
        self
    }
    pub fn capture(ui: &Client) -> Self {
        let mut drafts = ui.drafts.clone();
        if let Some(editor) = &ui.editor {
            let (key, path) = ui.draft_key(&editor.name);
            let old = drafts.get(&key);
            let draft = drafts::Draft {
                path,
                editor: editor.clone(),
                conflict: old.is_some_and(|d| d.conflict),
                observed_disk: old.and_then(|d| d.observed_disk.clone()),
            };
            drafts.insert(key, draft);
        }
        let mut node_drafts = ui.node_drafts.clone();
        if let Some(editor) = &ui.node_editor {
            let path = editor
                .source_path
                .clone()
                .unwrap_or_else(|| ui.default_nodes_path(&editor.name));
            let (key, path) = ui.node_draft_key(&editor.name, &path);
            let old = node_drafts.get(&key);
            let draft = drafts::Draft {
                path,
                editor: editor.clone(),
                conflict: old.is_some_and(|d| d.conflict),
                observed_disk: old.and_then(|d| d.observed_disk.clone()),
            };
            node_drafts.insert(key, draft);
        }
        let mut routing_drafts = ui.routing_drafts.clone();
        if let Some(editor) = &ui.rule_editor {
            let (key, path) = ui.routing_draft_key(&editor.name);
            let old = routing_drafts.get(&key);
            let draft = drafts::Draft {
                path,
                editor: editor.clone(),
                conflict: old.is_some_and(|d| d.conflict),
                observed_disk: old.and_then(|d| d.observed_disk.clone()),
            };
            routing_drafts.insert(key, draft);
        }
        Self {
            notify: ui.notify.clone(),
            rows: ui.rows.clone(),
            details: ui.details.clone(),
            drafts,
            node_drafts,
            routing_drafts,
            metadata_name: ui.active_editor().map(|e| e.name.clone()),
            active_node_source: ui.active_node_source.clone(),
            log_settings: ui.log_settings.clone(),
            state_dir: ui.state_dir.clone(),
        }
    }
    fn target(&self, name: &str) -> MetadataTarget {
        let row = self.rows.iter().find(|row| row.instance.name == name);
        MetadataTarget {
            name: name.into(),
            path: row.map(|r| r.instance.config.clone()).unwrap_or_default(),
            details: self.details.get(name).cloned().unwrap_or_default(),
        }
    }
    fn update_rows(&mut self, snapshot: &RowsSnapshot) {
        self.rows = snapshot.rows.clone();
        self.details = snapshot.details.clone().unwrap_or_default();
    }
    pub fn prepare(&self, name: String, disk: String) -> DocumentReady {
        let target = self.target(&name);
        let key = format!("{}\n{}", name, target.path.to_string_lossy());
        let draft = self
            .drafts
            .get(&key)
            .or_else(|| self.drafts.get(&format!("{name}\n")));
        if let Some(saved) = draft {
            let mut saved = saved.clone();
            saved.path = target.path;
            if !saved.editor.is_dirty() && !saved.conflict {
                saved.editor = Editor::new_config(name, disk);
                saved.conflict = false;
                saved.observed_disk = None;
                return DocumentReady {
                    editor: saved.editor.clone(),
                    observation: Some((key, saved)),
                    message: String::new(),
                };
            }
            saved.conflict = saved.editor.original != disk;
            saved.observed_disk = saved.conflict.then_some(disk);
            saved.editor.name = name;
            let message = if saved.conflict {
                t("Configuration changed on disk; draft retained. Saving will not overwrite external changes.")
            } else {
                t("Restored configuration draft")
            }
            .into();
            DocumentReady {
                editor: saved.editor.clone(),
                observation: Some((key, saved)),
                message,
            }
        } else {
            DocumentReady {
                editor: Editor::new_config(name, disk),
                observation: None,
                message: String::new(),
            }
        }
    }
    pub fn prepare_nodes(&self, name: String, doc: NodesDocument) -> DocumentReady {
        let path = doc.path.clone();
        let disk = if doc.exists || !doc.text.trim().is_empty() {
            doc.text.clone()
        } else {
            crate::app::Document::nodes_template().to_owned()
        };
        let key = format!("nodes:{name}\n{}", path.to_string_lossy());
        if let Some(saved) = self.node_drafts.get(&key) {
            let mut saved = saved.clone();
            saved.path = path.clone();
            if !saved.editor.is_dirty() && !saved.conflict {
                saved.editor = Editor::new_nodes(name, disk)
                    .with_source_path(Some(path))
                    .with_new_file(!doc.exists)
                    .with_read_only(!doc.writable);
                saved.conflict = false;
                saved.observed_disk = None;
                return DocumentReady {
                    editor: saved.editor.clone(),
                    observation: Some((key, saved)),
                    message: String::new(),
                };
            }
            let disk_changed = (saved.editor.new_file && doc.exists)
                || (!saved.editor.new_file && saved.editor.original != disk);
            saved.conflict = disk_changed;
            saved.observed_disk = disk_changed.then_some(disk);
            saved.editor.name = name;
            saved.editor.source_path = Some(path);
            saved.editor.read_only = !doc.writable;
            let message = if saved.conflict {
                t("Node file changed on disk; draft retained. Saving will not overwrite external changes.")
            } else {
                t("Restored nodes draft")
            }
            .into();
            DocumentReady {
                editor: saved.editor.clone(),
                observation: Some((key, saved)),
                message,
            }
        } else {
            DocumentReady {
                editor: Editor::new_nodes(name, disk)
                    .with_source_path(Some(path))
                    .with_new_file(!doc.exists)
                    .with_read_only(!doc.writable),
                observation: None,
                message: String::new(),
            }
        }
    }
    pub fn prepare_routing(&self, name: String, disk: String) -> DocumentReady {
        let target = self.target(&name);
        let path = astra_model::config::routing::routing_path_for(&target.path);
        let key = format!("routing:{name}\n{}", path.to_string_lossy());
        let draft = self
            .routing_drafts
            .get(&key)
            .or_else(|| self.routing_drafts.get(&format!("routing:{name}\n")));
        if let Some(saved) = draft {
            let mut saved = saved.clone();
            saved.path = path;
            if !saved.editor.is_dirty() && !saved.conflict {
                saved.editor = Editor::new_routing(name, disk);
                saved.conflict = false;
                saved.observed_disk = None;
                return DocumentReady {
                    editor: saved.editor.clone(),
                    observation: Some((key, saved)),
                    message: String::new(),
                };
            }
            saved.conflict = saved.editor.original != disk;
            saved.observed_disk = saved.conflict.then_some(disk);
            saved.editor.name = name;
            let message = if saved.conflict {
                t("Routing rules changed on disk; draft retained. Saving will not overwrite external changes.")
            } else {
                t("Restored routing draft")
            }
            .into();
            DocumentReady {
                editor: saved.editor.clone(),
                observation: Some((key, saved)),
                message,
            }
        } else {
            DocumentReady {
                editor: Editor::new_routing(name, disk),
                observation: None,
                message: String::new(),
            }
        }
    }
}

pub struct DocumentReady {
    pub editor: Editor,
    pub observation: Option<(String, drafts::Draft)>,
    message: String,
}

#[derive(Clone)]
pub struct MetadataTarget {
    pub name: String,
    path: PathBuf,
    details: InstanceDetails,
}
pub struct Metadata {
    target: MetadataTarget,
    subscriptions: Option<BTreeMap<String, SubscriptionNodes>>,
    tags: Option<Vec<String>>,
    unavailable: bool,
}
impl Metadata {
    fn apply_editor(&self, editor: &mut Editor) {
        if let Some(nodes) = &self.subscriptions {
            editor.set_subscription_nodes(nodes.clone());
        }
        if let Some(tags) = &self.tags {
            editor.set_node_tags(tags.clone());
        }
    }
    pub fn apply(self, ui: &mut Client) {
        let current = ui
            .rows
            .iter()
            .find(|row| row.instance.name == self.target.name);
        if current
            .map(|row| &row.instance.config)
            .unwrap_or(&PathBuf::new())
            != &self.target.path
        {
            return;
        }
        if let Some(nodes) = self.subscriptions {
            ui.cached_subscription_nodes
                .insert(self.target.name.clone(), nodes);
        }
        if let Some(tags) = self.tags {
            ui.cached_node_tags.insert(self.target.name.clone(), tags);
        }
        ui.sync_editor_tags();
        let active = ui.editor.as_ref().is_some_and(|e| e.name == self.target.name)
            || ui
                .node_editor
                .as_ref()
                .is_some_and(|e| e.name == self.target.name)
            || ui
                .rule_editor
                .as_ref()
                .is_some_and(|e| e.name == self.target.name);
        if active && self.unavailable {
            ui.message = "Node suggestions unavailable; manual entry is supported".into();
        }
    }
}
pub async fn metadata(socket: &std::path::Path, target: MetadataTarget) -> Metadata {
    let mut result = Metadata {
        target,
        subscriptions: None,
        tags: None,
        unavailable: false,
    };
    let target = &result.target;
    result.subscriptions = if target.details.subscription_nodes_supported {
        subscription_nodes(socket, target.name.clone()).await.ok()
    } else {
        let path = target.path.clone();
        tokio::task::spawn_blocking(move || crate::client::subscription_view::read(&path))
            .await
            .ok()
            .and_then(Result::ok)
    };
    if target.details.node_tags_supported {
        result.tags = node_tags(socket, target.name.clone()).await.ok();
    }
    result
}
pub fn metadata_target(ui: &Client) -> Option<MetadataTarget> {
    let editor = ui.active_editor()?;
    let row = ui.rows.iter().find(|row| row.instance.name == editor.name);
    Some(MetadataTarget {
        name: editor.name.clone(),
        path: row.map(|r| r.instance.config.clone()).unwrap_or_default(),
        details: ui.details.get(&editor.name).cloned().unwrap_or_default(),
    })
}

#[allow(clippy::large_enum_variant)]
pub enum JobResult {
    Done {
        message: String,
        rows: Option<RowsSnapshot>,
        quit: bool,
        persisted_change: bool,
    },
    StaleSession {
        name: String,
        message: String,
    },
    Document {
        prepared: DocumentReady,
        binding: Option<RowsSnapshot>,
    },
    NodesDocument {
        sources: Vec<NodeSourceInfo>,
        prepared: DocumentReady,
    },
    BundleSaved {
        name: String,
        message: String,
        sources: Vec<NodeSourceInfo>,
        metadata: Option<Metadata>,
        updated_config: Option<String>,
        switch_node_source: Option<PathBuf>,
        clear_node_path: Option<PathBuf>,
    },
    RoutingDocument {
        prepared: DocumentReady,
    },
    Metadata {
        value: Metadata,
        sources: Option<Vec<NodeSourceInfo>>,
        prepared_nodes: Option<DocumentReady>,
        message: String,
    },
    Runtime {
        name: String,
        snapshot: astra_model::runtime::Snapshot,
        message: String,
    },
    ConnectionInspection(astra_model::control::ConnectionInspection),
    ProfileInspection(ProfileInspection),
    ImportPreview(ImportPreview),
    ImportOutcome(ImportOutcome),
    DryRunOutcome(DryRunOutcome),
    ConfigHistory {
        instance: String,
        revisions: Vec<ConfigRevisionInfo>,
    },
    Health(HealthReport),
    DualExit(DualExitStatus),
    Logs(logs::Viewer),
    Diagnostics {
        view: crate::client::diagnostics::View,
    },
    Explanation(crate::client::explanation::View),
    Failed {
        message: String,
        observed: Option<DocumentReady>,
        remedy: Option<Remedy>,
    },
}
impl JobResult {
    pub fn failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }
    pub fn message(&self) -> String {
        match self {
            Self::Done { message, .. }
            | Self::BundleSaved { message, .. }
            | Self::StaleSession { message, .. }
            | Self::Metadata { message, .. }
            | Self::Runtime { message, .. }
            | Self::Failed { message, .. } => message.clone(),
            Self::ImportOutcome(outcome) => outcome.message.clone(),
            Self::DryRunOutcome(outcome) => outcome.message.clone(),
            Self::Document { prepared, .. }
            | Self::NodesDocument { prepared, .. }
            | Self::RoutingDocument { prepared } => prepared.message.clone(),
            _ => String::new(),
        }
    }
}
fn failure(error: impl std::fmt::Display) -> JobResult {
    JobResult::Failed {
        message: error.to_string(),
        observed: None,
        remedy: None,
    }
}
fn progress(message: String) {
    astra_ipc::progress::report("Working", message);
}

pub fn perform(
    socket: &std::path::Path,
    input: OperationInput,
    action: Action,
    origin: Option<(Prompt, String)>,
) -> futures_util::future::LocalBoxFuture<'_, JobResult> {
    // Keep each operation's await points in a separate poll function. In debug
    // builds, one large async match reserves stack temporaries for every arm,
    // including the operations that this task will never execute. Dispatch
    // before polling so the progress scope also carries only a pinned pointer.
    if let Action::Runtime { name, .. }
    | Action::WaitElevation { name, .. }
    | Action::TestGroupProgress { name, .. } = &action
    {
        return Box::pin(perform_runtime(socket, input, name.clone(), action));
    }
    if let Action::Diagnostics(name) = action {
        return Box::pin(async move {
            JobResult::Diagnostics {
                view: crate::client::diagnostics::View::start_with_notify(
                    socket,
                    name,
                    input.notify,
                ),
            }
        });
    }
    if let Action::Logs(name) = action {
        return Box::pin(perform_logs(socket, input, name));
    }
    if matches!(
        action,
        Action::ReadNodes { .. }
            | Action::SaveNodes { .. }
            | Action::SaveBundle { .. }
            | Action::SplitInlineNodes { .. }
            | Action::MigrateSubscriptions { .. }
            | Action::AttachNodeFile { .. }
            | Action::AddSubscriptionNodeFile { .. }
            | Action::DetachNodeFile { .. }
            | Action::ImportBundle { .. }
    ) {
        return Box::pin(perform_nodes_action(socket, input, action, origin));
    }
    Box::pin(perform_profile(socket, input, action, origin))
}

async fn resolve_core_target(
    socket: &std::path::Path,
    input: &OperationInput,
    name: &str,
) -> Result<(u32, PathBuf, String)> {
    let target = input.target(name);
    if let (Some(pid), Some(control_socket), Some(boot_id)) = (
        input
            .rows
            .iter()
            .find(|r| r.instance.name == name)
            .and_then(|r| r.pid),
        target.details.control_socket,
        target.details.boot_id,
    ) {
        return Ok((pid, control_socket, boot_id));
    }
    core_link::resolve_socket(socket, name).await
}

async fn perform_runtime(
    socket: &std::path::Path,
    input: OperationInput,
    name: String,
    action: Action,
) -> JobResult {
    let message = match &action {
        Action::WaitElevation { .. } => t("TUN enabled by the elevated core"),
        Action::TestGroupProgress { .. }
        | Action::Runtime {
            command: astra_model::runtime::Command::TestGroup(_),
            ..
        } => t("Group test completed"),
        Action::Runtime {
            command: astra_model::runtime::Command::TestNode { .. },
            ..
        } => t("Node test completed"),
        Action::Runtime {
            command: astra_model::runtime::Command::SelectFastest { .. },
            ..
        } => t("Selected lowest latency node"),
        _ => t("Runtime updated; profile unchanged"),
    }
    .into();
    let should_nudge = matches!(
        &action,
        Action::WaitElevation { .. }
            | Action::TestGroupProgress { .. }
            | Action::Runtime {
                command: astra_model::runtime::Command::SetMode(_)
                    | astra_model::runtime::Command::SystemProxy(_)
                    | astra_model::runtime::Command::Tun(_)
                    | astra_model::runtime::Command::AllowLan(_)
                    | astra_model::runtime::Command::SelectFastest { .. }
                    | astra_model::runtime::Command::TestNode { .. }
                    | astra_model::runtime::Command::SetChain { .. }
                    | astra_model::runtime::Command::Reset,
                ..
            }
    );
    let result = match action {
        Action::WaitElevation { name, ticket } => wait_elevation(socket, name, ticket).await,
        Action::TestGroupProgress {
            name,
            group,
            expected_pid,
        } => {
            match resolve_core_target(socket, &input, &name).await {
                Ok((pid, control_socket, boot_id)) => {
                    let (tx, mut rx) = tokio::sync::watch::channel(None);
                    let outer = astra_ipc::progress::sender();
                    let forward = tokio::spawn(async move {
                        while rx.changed().await.is_ok() {
                            let latest = rx.borrow_and_update().clone();
                            if let (Some(sender), Some(ev)) = (&outer, latest) {
                                sender.send_replace(Some(ev));
                            }
                        }
                    });
                    let res = core_link::test_group_with_progress(
                        &control_socket,
                        expected_pid.unwrap_or(pid),
                        &boot_id,
                        group,
                        tx,
                    )
                    .await;
                    let _ = forward.await;
                    res
                }
                Err(error) => Err(error),
            }
        }
        Action::Runtime {
            name,
            command: astra_model::runtime::Command::Tun(true),
            expected_pid,
        } if is_local_target() => {
            match request(
                socket,
                v2::RequestBody::Local(v2::LocalCommand::EnableTun {
                    instance: name,
                    expected_pid,
                }),
            )
            .await
            {
                Ok(body) => decode_runtime_snapshot(body),
                Err(error) => Err(error),
            }
        }
        Action::Runtime {
            name,
            command,
            expected_pid,
        } => {
            match resolve_core_target(socket, &input, &name).await {
                Ok((pid, control_socket, boot_id)) => {
                    core_link::runtime_cmd(
                        &control_socket,
                        expected_pid.unwrap_or(pid),
                        &boot_id,
                        command,
                    )
                    .await
                }
                Err(error) => Err(error),
            }
        }
        _ => unreachable!(),
    };
    match result {
        Ok(snapshot) => {
            if should_nudge {
                crate::client::feeds::nudge(&input.notify);
            }
            JobResult::Runtime {
                name,
                snapshot,
                message,
            }
        }
        Err(error) => failure(format!("{error:#}")),
    }
}

async fn perform_logs(
    socket: &std::path::Path,
    mut input: OperationInput,
    name: String,
) -> JobResult {
    let capture_supported = true;
    let mut viewer = logs::Viewer::new(
        name.clone(),
        input.log_settings.remove(&name).unwrap_or_default(),
    )
    .with_notify(input.notify.clone())
    .with_manager_socket(socket.to_owned());
    viewer.set_capture_supported(capture_supported);
    let result: Result<()> = async {
        viewer.capture_level = log_level(socket, &name).await?;
        let state_dir = if !input.state_dir.as_os_str().is_empty() {
            input.state_dir.clone()
        } else {
            match storage_paths(socket).await {
                Ok(paths) => paths.state,
                Err(_) => socket
                    .parent()
                    .unwrap_or(std::path::Path::new("."))
                    .to_path_buf(),
            }
        };
        let source = crate::client::tui_log::source_name(&name)
            .map(str::to_owned)
            .unwrap_or_else(|| name.clone());
        let directory = astra_platform::log_sessions::session_dir(&state_dir, &source);
        if crate::client::tui_log::source_name(&name).is_some() {
            let sessions = tokio::task::spawn_blocking({
                let state_dir = state_dir.clone();
                let source = source.clone();
                move || logs::list_sessions(&state_dir, &source)
            })
            .await
            .context("List log sessions")?;
            viewer.set_sessions(sessions, directory);
        } else {
            viewer.source_dir = directory;
        }
        viewer.connect(&state_dir).await
    }
    .await;
    match result {
        Ok(()) => JobResult::Logs(viewer),
        Err(error) => failure(format!("{error:#}")),
    }
}

async fn profile_failure(
    socket: &std::path::Path,
    input: &OperationInput,
    action: Action,
    _origin: Option<(Prompt, String)>,
    error: anyhow::Error,
) -> JobResult {
    let remedy = error
        .downcast_ref::<ApiFailure>()
        .and_then(|f| f.0.remedy.clone());
    let mut message = format!("{error:#}");
    let mut observed = None;
    let lower = message.to_ascii_lowercase();
    if lower.contains("file changed on disk") || lower.contains("file changed during validation") {
        match &action {
            Action::Save { name, .. } => {
                if let Ok(text) = document(socket, name.clone()).await {
                    observed = Some(input.prepare(name.clone(), text));
                    message.push_str("\nDraft retained. Overwrite disk or reload from disk.");
                }
            }
            Action::SaveNodes { name, path, .. } => {
                let target_path = path
                    .clone()
                    .unwrap_or_else(|| astra_model::config::nodes::nodes_path_for(&input.target(name).path));
                if let Ok(doc) = nodes_document(socket, name.clone(), Some(target_path)).await {
                    observed = Some(input.prepare_nodes(name.clone(), doc));
                    message.push_str("\nDraft retained. Overwrite disk or reload from disk.");
                }
            }
            Action::SaveRouting { name, .. } => {
                if let Ok(text) = routing_document(socket, name.clone()).await {
                    observed = Some(input.prepare_routing(name.clone(), text));
                    message.push_str("\nDraft retained. Overwrite disk or reload from disk.");
                }
            }
            Action::SplitInlineNodes { name, .. } | Action::MigrateSubscriptions { name, .. } => {
                if let Ok(text) = document(socket, name.clone()).await {
                    observed = Some(input.prepare(name.clone(), text));
                    message.push_str("\nDraft retained. Overwrite disk or reload from disk.");
                }
            }
            _ => {}
        }
    }
    JobResult::Failed {
        message,
        observed,
        remedy,
    }
}

async fn read_profile(
    socket: &std::path::Path,
    input: &OperationInput,
    name: String,
    text: String,
    binding: Option<RowsSnapshot>,
) -> JobResult {
    let mut prepared = input.prepare(name.clone(), text);
    let metadata = metadata(socket, input.target(&name)).await;
    metadata.apply_editor(&mut prepared.editor);
    if metadata.unavailable {
        prepared.message = "Node suggestions unavailable; manual entry is supported".into();
    }
    JobResult::Document { prepared, binding }
}

async fn read_nodes(
    socket: &std::path::Path,
    input: &OperationInput,
    name: String,
    sources: Vec<NodeSourceInfo>,
    doc: NodesDocument,
) -> JobResult {
    let mut prepared = input.prepare_nodes(name.clone(), doc);
    let metadata = metadata(socket, input.target(&name)).await;
    metadata.apply_editor(&mut prepared.editor);
    if metadata.unavailable {
        prepared.message = "Node suggestions unavailable; manual entry is supported".into();
    }
    JobResult::NodesDocument { sources, prepared }
}

async fn bundle_saved_result(
    socket: &std::path::Path,
    input: &OperationInput,
    name: String,
    message: String,
    updated_config: Option<String>,
    switch_node_source: Option<PathBuf>,
    clear_node_path: Option<PathBuf>,
) -> JobResult {
    let sources = node_sources(socket, name.clone()).await.unwrap_or_default();
    let meta = metadata(socket, input.target(&name)).await;
    JobResult::BundleSaved {
        name,
        message,
        sources,
        metadata: Some(meta),
        updated_config,
        switch_node_source,
        clear_node_path,
    }
}

async fn read_routing(
    socket: &std::path::Path,
    input: &OperationInput,
    name: String,
    text: String,
) -> JobResult {
    let mut prepared = input.prepare_routing(name.clone(), text);
    let metadata = metadata(socket, input.target(&name)).await;
    metadata.apply_editor(&mut prepared.editor);
    if metadata.unavailable {
        prepared.message = "Node suggestions unavailable; manual entry is supported".into();
    }
    JobResult::RoutingDocument { prepared }
}

fn command_for_profile(action: &Action) -> Result<v2::Command> {
    use v2::Command as C;
    Ok(match action {
        Action::Add(i) => C::Add {
            name: i.name.clone(),
            config: i.config.clone(),
        },
        Action::Create { name } => C::Create { name: name.clone() },
        Action::Remove(instance) => C::Remove {
            instance: instance.clone(),
        },
        Action::Start(instance) => C::Start {
            instance: instance.clone(),
        },
        Action::StartSilent(instance) => C::StartSilent {
            instance: instance.clone(),
        },
        Action::ForceStart(instance) => C::ForceStart {
            instance: instance.clone(),
        },
        Action::Stop(instance) => C::Stop {
            instance: instance.clone(),
        },
        Action::Connect {
            name,
            takeover,
            force,
        } => C::Connect {
            instance: name.clone(),
            takeover: *takeover,
            force: *force,
        },
        Action::Disconnect(instance) => C::Disconnect {
            instance: instance.clone(),
        },
        Action::ActivateProfile { name, force } => C::ActivateProfile {
            instance: name.clone(),
            force: *force,
        },
        Action::SetAutoStart { name, enabled } => C::SetAutoStart {
            instance: name.clone(),
            enabled: *enabled,
        },
        Action::ImportSource {
            name,
            source,
            activate,
        } => C::Import {
            instance: name.clone(),
            source: source.clone(),
            activate: *activate,
        },
        Action::AddRule {
            name,
            rule,
            position,
        } => C::AddRule {
            instance: name.clone(),
            rule: rule.clone(),
            position: *position,
        },
        Action::MoveRule {
            name,
            from_index,
            to_index,
        } => C::MoveRule {
            instance: name.clone(),
            from_index: *from_index,
            to_index: *to_index,
        },
        Action::UpdateRule { name, index, rule } => C::UpdateRule {
            instance: name.clone(),
            index: *index,
            rule: rule.clone(),
        },
        Action::DeleteRule { name, index } => C::DeleteRule {
            instance: name.clone(),
            index: *index,
        },
        Action::DryRunSave { name, files } => C::DryRunSave {
            instance: name.clone(),
            files: files.clone(),
        },
        Action::Rollback { name, revision } => C::Rollback {
            instance: name.clone(),
            revision: *revision,
        },
        Action::ApplyFix { name, fix_id } => C::ApplyFix {
            instance: name.clone(),
            fix_id: fix_id.clone(),
        },
        Action::ClearLatch => C::ClearLatch,
        Action::Restart(instance) => C::Restart {
            instance: instance.clone(),
        },
        Action::Reload(instance) => C::Reload {
            instance: instance.clone(),
        },
        Action::SetConfig(instance, path) => C::SetConfig {
            instance: instance.clone(),
            path: path.clone(),
        },
        Action::CloneConfig(instance, destination) => C::CloneConfig {
            instance: instance.clone(),
            destination: destination.clone(),
        },
        Action::Validate(instance) => C::Validate {
            instance: instance.clone(),
        },
        Action::Shutdown => C::Shutdown,
        Action::SetLogLevel { name, level } => C::SetLogLevel {
            instance: name.clone(),
            level: *level,
        },
        Action::UpdateSubscriptions(instance) => C::UpdateSubscriptions {
            instance: instance.clone(),
        },
        other => anyhow::bail!("Unsupported profile action: {other:?}"),
    })
}

async fn perform_nodes_action(
    socket: &std::path::Path,
    input: OperationInput,
    action: Action,
    origin: Option<(Prompt, String)>,
) -> JobResult {
    progress(format!(
        "{} · {}",
        action_description(&action),
        t("Waiting for manager confirmation")
    ));
    match action {
        Action::ReadNodes { name, path } => {
            let sources = match node_sources(socket, name.clone()).await {
                Ok(sources) => sources,
                Err(error) => {
                    return profile_failure(
                        socket,
                        &input,
                        Action::ReadNodes { name, path },
                        origin,
                        error,
                    )
                    .await
                }
            };
            let chosen = path
                .clone()
                .filter(|p| sources.iter().any(|s| &s.path == p))
                .or_else(|| sources.first().map(|s| s.path.clone()))
                .unwrap_or_else(|| {
                    astra_model::config::nodes::nodes_path_for(&input.target(&name).path)
                });
            match nodes_document(socket, name.clone(), Some(chosen)).await {
                Ok(doc) => read_nodes(socket, &input, name, sources, doc).await,
                Err(error) => {
                    profile_failure(
                        socket,
                        &input,
                        Action::ReadNodes { name, path },
                        origin,
                        error,
                    )
                    .await
                }
            }
        }
        Action::SaveNodes {
            name,
            path,
            original,
            text,
        } => {
            let target_path = path.clone().unwrap_or_else(|| {
                astra_model::config::nodes::nodes_path_for(&input.target(&name).path)
            });
            match save_nodes_document(
                socket,
                name.clone(),
                Some(target_path),
                original.clone(),
                text.clone(),
            )
            .await
            {
                Ok(message) => {
                    bundle_saved_result(socket, &input, name, message, None, None, None).await
                }
                Err(error) => {
                    profile_failure(
                        socket,
                        &input,
                        Action::SaveNodes {
                            name,
                            path,
                            original,
                            text,
                        },
                        origin,
                        error,
                    )
                    .await
                }
            }
        }
        Action::SaveBundle { name, files } => {
            match save_bundle(socket, name.clone(), files.clone()).await {
                Ok(message) => {
                    bundle_saved_result(socket, &input, name, message, None, None, None).await
                }
                Err(error) => {
                    profile_failure(
                        socket,
                        &input,
                        Action::SaveBundle { name, files },
                        origin,
                        error,
                    )
                    .await
                }
            }
        }
        Action::SplitInlineNodes {
            name,
            original,
            text,
        } => {
            let target_path = input.target(&name).path;
            let companion_path = astra_model::config::nodes::nodes_path_for(&target_path);
            let result: Result<(String, String, PathBuf)> = async {
                let doc =
                    nodes_document(socket, name.clone(), Some(companion_path.clone())).await?;
                let existing =
                    (doc.exists && !doc.text.trim().is_empty()).then_some(doc.text.as_str());
                let (config_text, final_nodes_text) =
                    Editor::split_inline_nodes_texts(&text, existing)?;
                let nodes_original = doc.exists.then_some(doc.text);
                let files = vec![
                    BundleFileWrite {
                        scope: FileScope::Nodes,
                        path: Some(companion_path.clone()),
                        original: nodes_original,
                        text: final_nodes_text,
                    },
                    BundleFileWrite {
                        scope: FileScope::Config,
                        path: None,
                        original: Some(original.clone()),
                        text: config_text.clone(),
                    },
                ];
                let message = save_bundle(socket, name.clone(), files).await?;
                Ok((message, config_text, companion_path.clone()))
            }
            .await;
            match result {
                Ok((message, config_text, clear_path)) => {
                    bundle_saved_result(
                        socket,
                        &input,
                        name,
                        message,
                        Some(config_text),
                        None,
                        Some(clear_path),
                    )
                    .await
                }
                Err(error) => {
                    profile_failure(
                        socket,
                        &input,
                        Action::SplitInlineNodes {
                            name,
                            original,
                            text,
                        },
                        origin,
                        error,
                    )
                    .await
                }
            }
        }
        Action::MigrateSubscriptions {
            name,
            original,
            text,
        } => {
            let target_path = input.target(&name).path;
            let base_dir = target_path
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let core_stem = target_path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(name.as_str())
                .to_owned();
            let result: Result<(String, String, Option<PathBuf>)> = async {
                let doc: toml_edit::DocumentMut = text.parse()?;
                let reserved = reserved_node_file_names(&core_stem, &base_dir, Some(&doc));
                let overlay = load_subscription_overlay(&target_path);
                let migration = astra_convert::subscription::migrate_subscriptions_to_node_files(
                    &core_stem,
                    &text,
                    &reserved,
                    overlay.as_ref(),
                )?
                .context(t("No subscriptions to migrate"))?;
                let first_path = migration
                    .node_files
                    .first()
                    .map(|f| base_dir.join(&f.file_name));
                let mut files: Vec<BundleFileWrite> = migration
                    .node_files
                    .into_iter()
                    .map(|nf| BundleFileWrite {
                        scope: FileScope::Nodes,
                        path: Some(base_dir.join(&nf.file_name)),
                        original: None,
                        text: nf.nodes_toml,
                    })
                    .collect();
                files.push(BundleFileWrite {
                    scope: FileScope::Config,
                    path: None,
                    original: Some(original.clone()),
                    text: migration.core_toml.clone(),
                });
                let message = save_bundle(socket, name.clone(), files).await?;
                Ok((message, migration.core_toml, first_path))
            }
            .await;
            match result {
                Ok((message, core_toml, switch_to)) => {
                    bundle_saved_result(
                        socket,
                        &input,
                        name,
                        message,
                        Some(core_toml),
                        switch_to,
                        None,
                    )
                    .await
                }
                Err(error) => {
                    profile_failure(
                        socket,
                        &input,
                        Action::MigrateSubscriptions {
                            name,
                            original,
                            text,
                        },
                        origin,
                        error,
                    )
                    .await
                }
            }
        }
        Action::AddSubscriptionNodeFile {
            name,
            sub_name,
            url,
        } => {
            let target_path = input.target(&name).path;
            let base_dir = target_path
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let core_stem = target_path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(name.as_str())
                .to_owned();
            let result: Result<(String, String, PathBuf)> = async {
                let config_original = document(socket, name.clone()).await?;
                crate::app::Document::parse(&config_original)?;
                let mut doc: toml_edit::DocumentMut = config_original.parse()?;
                let reserved = reserved_node_file_names(&core_stem, &base_dir, Some(&doc));
                let file_name = astra_convert::subscription::subscription_node_file_name(
                    &core_stem,
                    &sub_name,
                    &reserved,
                );
                let sub_path = base_dir.join(&file_name);
                let nodes_cfg = astra_model::config::nodes::NodesConfig {
                    subscription: Some(astra_model::config::subscription::Subscription {
                        url: url.clone(),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                let nodes_toml = toml::to_string_pretty(&nodes_cfg)?;
                push_node_file_entry(&mut doc, &base_dir, &file_name, &sub_path)?;
                let updated_config = doc.to_string();
                let files = vec![
                    BundleFileWrite {
                        scope: FileScope::Nodes,
                        path: Some(sub_path.clone()),
                        original: None,
                        text: nodes_toml,
                    },
                    BundleFileWrite {
                        scope: FileScope::Config,
                        path: None,
                        original: Some(config_original),
                        text: updated_config.clone(),
                    },
                ];
                let message = save_bundle(socket, name.clone(), files).await?;
                Ok((message, updated_config, sub_path))
            }
            .await;
            match result {
                Ok((message, updated_config, switch_to)) => {
                    bundle_saved_result(
                        socket,
                        &input,
                        name,
                        message,
                        Some(updated_config),
                        Some(switch_to),
                        None,
                    )
                    .await
                }
                Err(error) => {
                    profile_failure(
                        socket,
                        &input,
                        Action::AddSubscriptionNodeFile {
                            name,
                            sub_name,
                            url,
                        },
                        origin,
                        error,
                    )
                    .await
                }
            }
        }
        Action::AttachNodeFile { name, entry } => {
            let target_path = input.target(&name).path;
            let base_dir = target_path
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let core_stem = target_path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(name.as_str())
                .to_owned();
            let result: Result<(String, Option<String>, PathBuf)> = async {
                let config_original = document(socket, name.clone()).await?;
                crate::app::Document::parse(&config_original)?;
                let mut doc: toml_edit::DocumentMut = config_original.parse()?;
                let is_share = astra_convert::share::is_share(&entry);
                let unquoted = crate::app::import::path(&entry, &base_dir).ok();
                let existing_file = (!is_share)
                    .then(|| unquoted.as_ref().filter(|p| p.is_file()).cloned())
                    .flatten();
                let needs_convert = if is_share {
                    true
                } else if let Some(src_path) = &existing_file {
                    if !src_path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("toml"))
                    {
                        true
                    } else {
                        let content = tokio::fs::read_to_string(src_path).await.unwrap_or_default();
                        astra_convert::share::is_share(&content)
                            || crate::app::Document::validate_nodes_structure(&content).is_err()
                    }
                } else {
                    false
                };
                if needs_convert {
                    let imported = crate::app::import::nodes_file_at(&entry, &base_dir)?;
                    let raw_stem = if is_share {
                        "links"
                    } else {
                        existing_file
                            .as_ref()
                            .and_then(|p| p.file_stem())
                            .and_then(|s| s.to_str())
                            .unwrap_or("imported")
                    };
                    let sanitized_stem = sanitize_node_stem(raw_stem);
                    let reserved = reserved_node_file_names(&core_stem, &base_dir, Some(&doc));
                    let file_name = astra_convert::subscription::subscription_node_file_name(
                        &core_stem,
                        &sanitized_stem,
                        &reserved,
                    );
                    let new_path = base_dir.join(&file_name);
                    push_node_file_entry(&mut doc, &base_dir, &file_name, &new_path)?;
                    let updated_config = doc.to_string();
                    let files = vec![
                        BundleFileWrite {
                            scope: FileScope::Nodes,
                            path: Some(new_path.clone()),
                            original: None,
                            text: imported.text,
                        },
                        BundleFileWrite {
                            scope: FileScope::Config,
                            path: None,
                            original: Some(config_original),
                            text: updated_config.clone(),
                        },
                    ];
                    let mut message = save_bundle(socket, name.clone(), files).await?;
                    if !imported.warnings.is_empty() {
                        message = format!(
                            "{message} ({})",
                            imported.warnings.join("; ")
                        );
                    }
                    Ok((message, Some(updated_config), new_path))
                } else {
                    let resolved = astra_model::config::resolve(&base_dir, &entry);
                    push_node_file_entry(&mut doc, &base_dir, &entry, &resolved)?;
                    let updated_config = doc.to_string();
                    let exists =
                        match nodes_document(socket, name.clone(), Some(resolved.clone())).await {
                            Ok(d) => d.exists,
                            Err(_) => tokio::fs::try_exists(&resolved).await.unwrap_or(false),
                        };
                    let mut files = Vec::new();
                    if !exists {
                        files.push(BundleFileWrite {
                            scope: FileScope::Nodes,
                            path: Some(resolved.clone()),
                            original: None,
                            text: crate::app::Document::nodes_template().to_owned(),
                        });
                    }
                    files.push(BundleFileWrite {
                        scope: FileScope::Config,
                        path: None,
                        original: Some(config_original),
                        text: updated_config.clone(),
                    });
                    let message = save_bundle(socket, name.clone(), files).await?;
                    Ok((message, Some(updated_config), resolved))
                }
            }
            .await;
            match result {
                Ok((message, updated_config, switch_to)) => {
                    bundle_saved_result(
                        socket,
                        &input,
                        name,
                        message,
                        updated_config,
                        Some(switch_to),
                        None,
                    )
                    .await
                }
                Err(error) => {
                    profile_failure(
                        socket,
                        &input,
                        Action::AttachNodeFile { name, entry },
                        origin,
                        error,
                    )
                    .await
                }
            }
        }
        Action::DetachNodeFile { name, path } => {
            let target_path = input.target(&name).path;
            let base_dir = target_path
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let result: Result<(String, Option<PathBuf>)> = async {
                let config_original = document(socket, name.clone()).await?;
                crate::app::Document::parse(&config_original)?;
                let mut doc: toml_edit::DocumentMut = config_original.parse()?;
                let mut removed = false;
                let empty = if let Some(list) = doc
                    .as_table_mut()
                    .get_mut("node_files")
                    .and_then(toml_edit::Item::as_array_mut)
                {
                    let mut index = list.len();
                    while index > 0 {
                        index -= 1;
                        let matches = list.get(index).and_then(|v| v.as_str()).is_some_and(|item| {
                            astra_model::config::resolve(&base_dir, item) == path
                        });
                        if matches {
                            list.remove(index);
                            removed = true;
                        }
                    }
                    list.is_empty()
                } else {
                    false
                };
                anyhow::ensure!(removed, "External node file is not attached in node_files");
                if empty {
                    doc.as_table_mut().remove("node_files");
                }
                let updated_config = doc.to_string();
                let files = vec![BundleFileWrite {
                    scope: FileScope::Config,
                    path: None,
                    original: Some(config_original),
                    text: updated_config,
                }];
                let message = save_bundle(socket, name.clone(), files).await?;
                let sources = node_sources(socket, name.clone()).await.unwrap_or_default();
                Ok((message, sources.first().map(|s| s.path.clone())))
            }
            .await;
            match result {
                Ok((message, switch_to)) => {
                    bundle_saved_result(
                        socket,
                        &input,
                        name,
                        message,
                        None,
                        switch_to,
                        Some(path),
                    )
                    .await
                }
                Err(error) => {
                    profile_failure(
                        socket,
                        &input,
                        Action::DetachNodeFile { name, path },
                        origin,
                        error,
                    )
                    .await
                }
            }
        }
        Action::ImportBundle {
            name,
            core_original,
            core_toml,
            nodes_toml,
            routing_toml,
        } => {
            let target_path = input.target(&name).path;
            let result: Result<String> = async {
                let config_original = if core_original.is_empty() {
                    document(socket, name.clone()).await?
                } else {
                    core_original.clone()
                };
                let mut files = Vec::new();
                if let Some(nodes_text) = nodes_toml.clone() {
                    let nodes_path = astra_model::config::nodes::nodes_path_for(&target_path);
                    let nodes_original =
                        match nodes_document(socket, name.clone(), Some(nodes_path.clone())).await {
                            Ok(doc) if doc.exists => Some(doc.text),
                            _ => None,
                        };
                    files.push(BundleFileWrite {
                        scope: FileScope::Nodes,
                        path: Some(nodes_path),
                        original: nodes_original,
                        text: nodes_text,
                    });
                }
                if let Some(routing_text) = routing_toml.clone() {
                    let routing_path =
                        astra_model::config::routing::routing_path_for(&target_path);
                    let routing_original =
                        if tokio::fs::try_exists(&routing_path).await.unwrap_or(false) {
                            routing_document(socket, name.clone()).await.ok()
                        } else {
                            None
                        };
                    files.push(BundleFileWrite {
                        scope: FileScope::Routing,
                        path: Some(routing_path),
                        original: routing_original,
                        text: routing_text,
                    });
                }
                files.push(BundleFileWrite {
                    scope: FileScope::Config,
                    path: None,
                    original: Some(config_original),
                    text: core_toml.clone(),
                });
                save_bundle(socket, name.clone(), files).await
            }
            .await;
            match result {
                Ok(message) => {
                    bundle_saved_result(
                        socket,
                        &input,
                        name,
                        message,
                        Some(core_toml),
                        None,
                        None,
                    )
                    .await
                }
                Err(error) => {
                    profile_failure(
                        socket,
                        &input,
                        Action::ImportBundle {
                            name,
                            core_original,
                            core_toml,
                            nodes_toml,
                            routing_toml,
                        },
                        origin,
                        error,
                    )
                    .await
                }
            }
        }
        _ => unreachable!(),
    }
}

async fn perform_profile(
    socket: &std::path::Path,
    mut input: OperationInput,
    mut action: Action,
    mut origin: Option<(Prompt, String)>,
) -> JobResult {
    let mut binding = None;
    loop {
        progress(format!(
            "{} · {}",
            action_description(&action),
            t("Waiting for manager confirmation")
        ));
        match action {
            Action::List => match instances(socket).await {
                Ok(snapshot) => {
                    return JobResult::Done {
                        message: String::new(),
                        rows: Some(snapshot),
                        quit: false,
                        persisted_change: false,
                    }
                }
                Err(error) => return profile_failure(socket, &input, action, origin, error).await,
            },
            Action::InspectProfile(name) => match inspect_profile(socket, name.clone()).await {
                Ok(report) => return JobResult::ProfileInspection(report),
                Err(error) => {
                    return profile_failure(
                        socket,
                        &input,
                        Action::InspectProfile(name),
                        origin,
                        error,
                    )
                    .await
                }
            },
            Action::PreviewImport(source) => {
                match preview_import(socket, source.clone()).await {
                    Ok(preview) => return JobResult::ImportPreview(preview),
                    Err(error) => {
                        return profile_failure(
                            socket,
                            &input,
                            Action::PreviewImport(source),
                            origin,
                            error,
                        )
                        .await
                    }
                }
            }
            Action::ConfigHistory(name) => match config_history(socket, name.clone()).await {
                Ok(revisions) => {
                    return JobResult::ConfigHistory {
                        instance: name,
                        revisions,
                    }
                }
                Err(error) => {
                    return profile_failure(
                        socket,
                        &input,
                        Action::ConfigHistory(name),
                        origin,
                        error,
                    )
                    .await
                }
            },
            Action::Health(name) => match health(socket, name.clone()).await {
                Ok(report) => return JobResult::Health(report),
                Err(error) => {
                    return profile_failure(socket, &input, Action::Health(name), origin, error)
                        .await
                }
            },
            Action::DualExitProbe {
                name,
                force_refresh,
            } => match dual_exit_probe(socket, name.clone(), force_refresh).await {
                Ok(status) => return JobResult::DualExit(status),
                Err(error) => {
                    return profile_failure(
                        socket,
                        &input,
                        Action::DualExitProbe {
                            name,
                            force_refresh,
                        },
                        origin,
                        error,
                    )
                    .await
                }
            },
            Action::InspectConnection {
                name,
                connection_id,
            } => {
                let result = async {
                    let (pid, control_socket, boot_id) =
                        resolve_core_target(socket, &input, &name).await?;
                    core_link::inspect_connection(&control_socket, pid, &boot_id, connection_id)
                        .await
                }
                .await;
                match result {
                    Ok(inspection) => return JobResult::ConnectionInspection(inspection),
                    Err(error) => return failure(format!("{error:#}")),
                }
            }
            Action::ReallocatePortAndConnect {
                name,
                listener,
                port,
            } => {
                let result: Result<String> = async {
                    let original = document(socket, name.clone()).await?;
                    let updated = update_listener_port(&original, &listener, port)?;
                    save_document(socket, name.clone(), original, updated).await?;
                    let takeover = input.target(&name).details.inbound_takeover;
                    let response = execute(
                        socket,
                        v2::Command::Connect {
                            instance: name.clone(),
                            takeover,
                            force: false,
                        },
                    )
                    .await?;
                    done_message(response)
                }
                .await;
                match result {
                    Ok(message) => {
                        crate::client::feeds::nudge(&input.notify);
                        return JobResult::Done {
                            message,
                            rows: None,
                            quit: false,
                            persisted_change: true,
                        };
                    }
                    Err(error) => {
                        return profile_failure(
                            socket,
                            &input,
                            Action::Connect {
                                name,
                                takeover: None,
                                force: false,
                            },
                            origin,
                            error,
                        )
                        .await;
                    }
                }
            }
            Action::Read(name) => match document(socket, name.clone()).await {
                Ok(text) => return read_profile(socket, &input, name, text, binding).await,
                Err(error) => {
                    return profile_failure(socket, &input, Action::Read(name), origin, error).await
                }
            },
            Action::ReadRouting(name) => match routing_document(socket, name.clone()).await {
                Ok(text) => return read_routing(socket, &input, name, text).await,
                Err(error) => {
                    return profile_failure(
                        socket,
                        &input,
                        Action::ReadRouting(name),
                        origin,
                        error,
                    )
                    .await
                }
            },
            Action::Save {
                name,
                original,
                text,
            } => match save_document(socket, name.clone(), original.clone(), text.clone()).await {
                Ok(message) => {
                    return JobResult::Done {
                        message,
                        rows: None,
                        quit: false,
                        persisted_change: true,
                    }
                }
                Err(error) => {
                    return profile_failure(
                        socket,
                        &input,
                        Action::Save {
                            name,
                            original,
                            text,
                        },
                        origin,
                        error,
                    )
                    .await
                }
            },
            Action::SaveRouting {
                name,
                original,
                text,
            } => {
                match save_routing_document(socket, name.clone(), original.clone(), text.clone())
                    .await
                {
                    Ok(message) => {
                        return JobResult::Done {
                            message,
                            rows: None,
                            quit: false,
                            persisted_change: true,
                        }
                    }
                    Err(error) => {
                        return profile_failure(
                            socket,
                            &input,
                            Action::SaveRouting {
                                name,
                                original,
                                text,
                            },
                            origin,
                            error,
                        )
                        .await
                    }
                }
            }
            Action::ExplainRoute { name, request } => {
                let result = async {
                    let (pid, control_socket, boot_id) =
                        resolve_core_target(socket, &input, &name).await?;
                    core_link::explain_route(&control_socket, pid, &boot_id, request).await
                }
                .await;
                match result {
                    Ok(report) => {
                        return JobResult::Explanation(crate::client::explanation::View {
                            report,
                            scroll: 0,
                        })
                    }
                    Err(error) => return failure(format!("{error:#}")),
                }
            }
            _ => {}
        }
        let command = match command_for_profile(&action) {
            Ok(command) => command,
            Err(error) => return profile_failure(socket, &input, action, origin, error).await,
        };
        let response = match execute(socket, command).await {
            Ok(response) => response,
            Err(error) => return profile_failure(socket, &input, action, origin, error).await,
        };
        if let v2::ResponseBody::StartOutcome(outcome) = response {
            let target_name = match &action {
                Action::Start(n)
                | Action::Connect { name: n, .. }
                | Action::ActivateProfile { name: n, .. }
                | Action::Restart(n)
                | Action::Validate(n) => n.clone(),
                _ => String::new(),
            };
            match outcome {
                v2::StartOutcome::Started { message } => {
                    crate::client::feeds::nudge(&input.notify);
                    return JobResult::Done {
                        message,
                        rows: None,
                        quit: false,
                        persisted_change: false,
                    };
                }
                v2::StartOutcome::ConfigRegenerated(doc) => {
                    let name = if target_name.is_empty() {
                        doc.instance
                    } else {
                        target_name
                    };
                    let mut prepared = input.prepare(name.clone(), doc.text);
                    metadata(socket, input.target(&name))
                        .await
                        .apply_editor(&mut prepared.editor);
                    prepared.message = "Review configuration · Ctrl-S save".into();
                    return JobResult::Document { prepared, binding };
                }
                v2::StartOutcome::StaleSession { message } => {
                    return JobResult::StaleSession {
                        name: target_name,
                        message,
                    };
                }
            }
        }
        match response {
            v2::ResponseBody::ImportOutcome(outcome) => {
                crate::client::feeds::nudge(&input.notify);
                return JobResult::ImportOutcome(outcome);
            }
            v2::ResponseBody::DryRunOutcome(outcome) => {
                return JobResult::DryRunOutcome(outcome);
            }
            v2::ResponseBody::SaveOutcome(outcome) => {
                let ok = matches!(
                    outcome.state,
                    v2::SaveState::Applied | v2::SaveState::NextStart | v2::SaveState::Restored
                );
                if !ok {
                    return JobResult::Failed {
                        message: outcome.message,
                        observed: None,
                        remedy: None,
                    };
                }
                crate::client::feeds::nudge(&input.notify);
                return JobResult::Done {
                    message: outcome.message,
                    rows: None,
                    quit: false,
                    persisted_change: true,
                };
            }
            _ => {}
        }
        let message = match done_message(response) {
            Ok(message) => message,
            Err(error) => return profile_failure(socket, &input, action, origin, error).await,
        };
        match action {
            Action::Create { name } => {
                if let Ok(snapshot) = instances(socket).await {
                    input.update_rows(&snapshot);
                    binding = Some(snapshot);
                }
                action = Action::Read(name);
                origin = None;
            }
            Action::Add(instance) => {
                if let Ok(snapshot) = instances(socket).await {
                    input.update_rows(&snapshot);
                    binding = Some(snapshot);
                }
                action = Action::Read(instance.name);
                origin = None;
            }
            Action::SetConfig(name, _) => {
                if let Ok(snapshot) = instances(socket).await {
                    input.update_rows(&snapshot);
                    binding = Some(snapshot);
                }
                action = Action::Read(name);
                origin = None;
            }
            Action::UpdateSubscriptions(name) => {
                let sources = node_sources(socket, name.clone()).await.ok();
                let prepared_nodes = if let Some(path) = input.active_node_source.clone() {
                    nodes_document(socket, name.clone(), Some(path))
                        .await
                        .ok()
                        .map(|doc| input.prepare_nodes(name.clone(), doc))
                } else {
                    None
                };
                if let Some(meta_name) = input.metadata_name.as_ref() {
                    return JobResult::Metadata {
                        value: metadata(socket, input.target(meta_name)).await,
                        sources,
                        prepared_nodes,
                        message,
                    };
                }
                return JobResult::Metadata {
                    value: metadata(socket, input.target(&name)).await,
                    sources,
                    prepared_nodes,
                    message,
                };
            }
            Action::Shutdown => {
                return JobResult::Done {
                    message,
                    rows: None,
                    quit: true,
                    persisted_change: false,
                }
            }
            Action::SetLogLevel { level, .. } => {
                return JobResult::Done {
                    message: tr!("记录级别已改为 {}，无需重启", level.as_str()),
                    rows: None,
                    quit: false,
                    persisted_change: false,
                }
            }
            _ => {
                return JobResult::Done {
                    message,
                    rows: None,
                    quit: false,
                    persisted_change: false,
                }
            }
        }
    }
}

pub fn merge_observation(ui: &mut Client, prepared: &DocumentReady) {
    let Some((key, observed)) = &prepared.observation else {
        return;
    };
    let scope = observed.editor.scope;
    let current_editor = match scope {
        EditorScope::Routing => ui.rule_editor.as_ref(),
        EditorScope::Nodes => ui.node_editor.as_ref().filter(|e| {
            e.name == observed.editor.name && e.source_path == observed.editor.source_path
        }),
        EditorScope::Config => ui.editor.as_ref(),
    };
    if current_editor
        .is_some_and(|e| e.name == observed.editor.name && e.original != observed.editor.original)
    {
        return;
    }
    let drafts = match scope {
        EditorScope::Routing => &mut ui.routing_drafts,
        EditorScope::Nodes => &mut ui.node_drafts,
        EditorScope::Config => &mut ui.drafts,
    };
    if let Some(current) = drafts.get_mut(key) {
        if current.editor.original == observed.editor.original {
            current.conflict = observed.conflict;
            current.observed_disk = observed.observed_disk.clone();
        }
    } else {
        drafts.insert(key.clone(), observed.clone());
    }
}

#[derive(Clone, Copy)]
pub struct ApplyContext {
    pub same: bool,
    pub log_target_current: bool,
    pub background: bool,
}
pub trait OperationHost {
    fn client_mut(&mut self) -> &mut Client;
    fn accept_runtime(&mut self, name: String, snapshot: astra_model::runtime::Snapshot);
}
impl OperationHost for Client {
    fn client_mut(&mut self) -> &mut Client {
        self
    }
    fn accept_runtime(&mut self, name: String, snapshot: astra_model::runtime::Snapshot) {
        Client::accept_runtime(self, name, snapshot);
    }
}
impl Client {
    pub fn apply_operation(
        &mut self,
        result: JobResult,
        action: &Action,
        context: ApplyContext,
    ) -> bool {
        apply_operation(self, result, action, context)
    }
}
pub fn apply_operation<H: OperationHost>(
    host: &mut H,
    result: JobResult,
    action: &Action,
    context: ApplyContext,
) -> bool {
    if let JobResult::Runtime {
        name,
        snapshot,
        message,
    } = result
    {
        host.client_mut().overlays.operation_failed = false;
        host.client_mut().overlays.refresh_paused = false;
        if context.same {
            host.accept_runtime(name, snapshot);
        }
        let client = host.client_mut();
        client.message = message;
        client.tasks.notice_result(&client.message, false);
        return false;
    }
    let ui = host.client_mut();
    let failed = result.failed();
    if failed {
        ui.reject_proxy_selection(action);
    }
    let message = result.message();
    let mut quit = false;
    ui.overlays.operation_failed = failed;
    if failed {
        ui.overlays.search_on_open = false;
    } else {
        ui.overlays.refresh_paused = false;
    }
    if let Action::Save {
        name,
        original,
        text,
    } = action
    {
        let connect = ui.pending_connect.take();
        if !failed {
            ui.clear_editor_error();
            for draft in ui
                .drafts
                .values_mut()
                .filter(|d| d.editor.name == *name && d.editor.original == *original)
            {
                draft.editor.set_original(text.clone());
                draft.conflict = false;
                draft.observed_disk = None;
            }
            if let Some(editor) = ui
                .editor
                .as_mut()
                .filter(|e| e.name == *name && (e.original == *original || e.original == *text))
            {
                editor.set_original(text.clone());
                editor.banner_error = None;
            }
            if connect.as_deref() == Some(name.as_str()) {
                let running = ui
                    .rows
                    .iter()
                    .any(|r| r.instance.name == *name && r.pid.is_some());
                ui.pending_post_save_action = Some(if running {
                    Action::Reload(name.clone())
                } else {
                    Action::Start(name.clone())
                });
            }
        } else {
            ui.pending_post_save_action = None;
        }
    }
    if let Action::SaveNodes {
        name,
        path,
        original,
        text,
    } = action
    {
        let connect = ui.pending_connect.take();
        if !failed {
            ui.clear_editor_error();
            let target_path = path.clone().unwrap_or_else(|| ui.default_nodes_path(name));
            let (key, _) = ui.node_draft_key(name, &target_path);
            if let Some(draft) = ui.node_drafts.get_mut(&key) {
                draft.editor.set_original(text.clone());
                draft.conflict = false;
                draft.observed_disk = None;
            }
            if let Some(editor) = ui.node_editor.as_mut().filter(|e| {
                e.name == *name
                    && e.source_path.as_ref() == Some(&target_path)
                    && (e.original_for_save() == *original || e.original == *text)
            }) {
                editor.set_original(text.clone());
                editor.banner_error = None;
            }
            if connect.as_deref() == Some(name.as_str()) {
                let running = ui
                    .rows
                    .iter()
                    .any(|r| r.instance.name == *name && r.pid.is_some());
                ui.pending_post_save_action = Some(if running {
                    Action::Reload(name.clone())
                } else {
                    Action::Start(name.clone())
                });
            }
        } else {
            ui.pending_post_save_action = None;
        }
    }
    if let Action::SaveRouting {
        name,
        original,
        text,
    } = action
    {
        let connect = ui.pending_connect.take();
        if !failed {
            ui.clear_editor_error();
            for draft in ui
                .routing_drafts
                .values_mut()
                .filter(|d| d.editor.name == *name && d.editor.original == *original)
            {
                draft.editor.set_original(text.clone());
                draft.conflict = false;
                draft.observed_disk = None;
            }
            if let Some(editor) = ui
                .rule_editor
                .as_mut()
                .filter(|e| e.name == *name && (e.original == *original || e.original == *text))
            {
                editor.set_original(text.clone());
                editor.banner_error = None;
            }
            if connect.as_deref() == Some(name.as_str()) {
                let running = ui
                    .rows
                    .iter()
                    .any(|r| r.instance.name == *name && r.pid.is_some());
                ui.pending_post_save_action = Some(if running {
                    Action::Reload(name.clone())
                } else {
                    Action::Start(name.clone())
                });
            }
        } else {
            ui.pending_post_save_action = None;
        }
    }
    match result {
        JobResult::Done {
            rows,
            quit: exit,
            persisted_change,
            ..
        } => {
            if let Some(reply) = rows {
                // The subscription owns live rows while jobs run; an older
                // command reply must not rewind a newer PID/state snapshot.
                if !context.background {
                    ui.update_rows(reply);
                }
            }
            if persisted_change {
                ui.set_persistent_rollback_toast(if message.is_empty() {
                    action.summary().to_owned()
                } else {
                    message.clone()
                });
                ui.record_audit(
                    crate::client::protocol::id(),
                    action.summary(),
                    if message.is_empty() { "已生效" } else { message.as_str() },
                    true,
                );
            }
            if let Action::Remove(name) = action {
                if ui.active_profile.as_deref() == Some(name.as_str()) {
                    ui.active_profile = None;
                }
                if ui.node_editor.as_ref().is_some_and(|e| e.name == *name) {
                    ui.node_editor = None;
                }
                if ui.node_sources_instance.as_deref() == Some(name.as_str()) {
                    ui.node_sources.clear();
                    ui.node_sources_instance = None;
                    ui.active_node_source = None;
                }
                ui.node_drafts.retain(|_, d| d.editor.name != *name);
                if ui.rule_editor.as_ref().is_some_and(|e| e.name == *name) {
                    ui.rule_editor = None;
                }
                ui.routing_drafts.retain(|_, d| d.editor.name != *name);
            }
            if matches!(
                action,
                Action::AddRule { .. }
                    | Action::MoveRule { .. }
                    | Action::UpdateRule { .. }
                    | Action::DeleteRule { .. }
                    | Action::Rollback { .. }
            ) {
                ui.rule_editor = None;
                if ui.page == crate::client::navigation::RULES {
                    if let Some(name) = ui.active_core().map(|r| r.instance.name.clone()) {
                        ui.pending_post_save_action = Some(Action::ReadRouting(name));
                    }
                }
            }
            if matches!(action, Action::ApplyFix { .. } | Action::Rollback { .. })
                && ui.page == crate::client::navigation::DOCTOR
            {
                if let Some(name) = ui.active_core().map(|r| r.instance.name.clone()) {
                    ui.pending_post_save_action = Some(Action::Health(name));
                }
            }
            quit = exit;
            if let Action::SetLogLevel { name, level } = action {
                if let Some(viewer) = ui.viewer.as_mut().filter(|v| v.name == *name) {
                    viewer.capture_changed(*level);
                }
            }
        }
        JobResult::StaleSession { name, .. } => {
            ui.prompt(Prompt::ForceTakeover {
                instance: name,
                stale_pid: None,
            });
        }
        JobResult::ConnectionInspection(inspection) => {
            ui.activity.inspect_loading = false;
            ui.activity.inspect_error = None;
            ui.activity.inspected_id = Some(inspection.connection.id);
            ui.activity.inspected = Some(inspection);
        }
        JobResult::ProfileInspection(report) => {
            ui.profiles.set_inspection(report);
        }
        JobResult::ImportPreview(preview) => {
            ui.wizard.preview_loading = false;
            ui.wizard.preview_error = None;
            ui.wizard.preview = Some(preview);
        }
        JobResult::ImportOutcome(outcome) => {
            ui.wizard.submitting = false;
            ui.wizard.open = false;
            ui.wizard.skipped = true;
            if outcome.activated {
                ui.active_profile = Some(outcome.instance.clone());
            }
            ui.set_persistent_rollback_toast(outcome.message.clone());
            ui.record_audit(
                crate::client::protocol::id(),
                "Import",
                &outcome.message,
                true,
            );
        }
        JobResult::DryRunOutcome(outcome) => {
            ui.rules.dry_run.in_flight = false;
            ui.rules.dry_run.error = None;
            ui.rules.dry_run.outcome = Some(outcome);
        }
        JobResult::ConfigHistory {
            instance,
            revisions,
        } => {
            ui.persistent_rollback.set_revisions(instance, revisions);
        }
        JobResult::Health(report) => {
            ui.doctor.set_report(report);
        }
        JobResult::DualExit(status) => {
            ui.runtime.dual_exit = Some(status);
        }
        JobResult::Document { prepared, binding } => {
            merge_observation(ui, &prepared);
            let name = prepared.editor.name.clone();
            if context.same && (ui.editor.is_none() || !context.background) {
                if let Some(reply) = binding {
                    if !context.background {
                        ui.update_rows(reply);
                    }
                }
                if matches!(action, Action::Create { .. } | Action::Add(_)) {
                    ui.active_profile = Some(name.clone());
                }
                if let Some(index) = ui.rows.iter().position(|r| r.instance.name == name) {
                    ui.selected_profile = index;
                }
                ui.clear_editor_error();
                ui.editor = Some(prepared.editor);
                ui.sync_editor_tags();
                ui.apply_pending_search();
            } else {
                ui.overlays.ready_editors.insert(name, prepared.editor);
            }
        }
        JobResult::NodesDocument { sources, prepared } => {
            merge_observation(ui, &prepared);
            let name = prepared.editor.name.clone();
            let path = prepared.editor.source_path.clone();
            if context.same
                && ui.active_core().is_some_and(|r| r.instance.name == name)
            {
                ui.node_sources_instance = Some(name.clone());
                ui.node_sources = sources;
                if let Some(path) = &path {
                    ui.active_node_source = Some(path.clone());
                }
            }
            if context.same
                && ui.page == crate::client::navigation::PROXIES
                && ui.active_core().is_some_and(|r| r.instance.name == name)
                && (ui.node_editor.is_none() || !context.background)
            {
                ui.node_editor = Some(prepared.editor);
                ui.sync_editor_tags();
                ui.apply_pending_search();
            }
        }
        JobResult::BundleSaved {
            name,
            sources,
            metadata,
            updated_config,
            switch_node_source,
            clear_node_path,
            ..
        } => {
            if ui.active_core().is_some_and(|r| r.instance.name == name) {
                ui.node_sources_instance = Some(name.clone());
                ui.node_sources = sources;
            }
            if let Some(clear_path) = clear_node_path {
                let (key, _) = ui.node_draft_key(&name, &clear_path);
                ui.node_drafts.remove(&key);
                if ui
                    .node_editor
                    .as_ref()
                    .is_some_and(|e| e.name == name && e.source_path.as_ref() == Some(&clear_path))
                {
                    ui.node_editor = None;
                }
            }
            if let Some(config_text) = updated_config {
                let (key, _) = ui.draft_key(&name);
                if let Some(draft) = ui.drafts.get_mut(&key) {
                    let _ = draft.editor.import(config_text.clone());
                    draft.editor.set_original(config_text.clone());
                    draft.conflict = false;
                    draft.observed_disk = None;
                }
                if let Some(editor) = ui.editor.as_mut().filter(|e| e.name == name) {
                    let _ = editor.import(config_text.clone());
                    editor.set_original(config_text);
                    editor.banner_error = None;
                }
                if matches!(action, Action::ImportBundle { .. }) {
                    if ui.node_editor.as_ref().is_some_and(|e| e.name == name) {
                        ui.node_editor = None;
                    }
                    ui.node_drafts.retain(|_, d| d.editor.name != name);
                    if ui.rule_editor.as_ref().is_some_and(|e| e.name == name) {
                        ui.rule_editor = None;
                    }
                    ui.routing_drafts.retain(|_, d| d.editor.name != name);
                }
            }
            if let Some(switch_to) = switch_node_source {
                ui.active_node_source = Some(switch_to);
                ui.node_editor = None;
            }
            if matches!(action, Action::AddSubscriptionNodeFile { .. }) {
                ui.pending_post_save_action = Some(Action::UpdateSubscriptions(name.clone()));
            }
            if let Some(meta) = metadata {
                meta.apply(ui);
            } else {
                ui.sync_editor_tags();
            }
        }
        JobResult::RoutingDocument { prepared } => {
            merge_observation(ui, &prepared);
            let name = prepared.editor.name.clone();
            if context.same
                && ui.page == crate::client::navigation::RULES
                && ui.active_core().is_some_and(|r| r.instance.name == name)
                && (ui.rule_editor.is_none() || !context.background)
            {
                ui.rule_editor = Some(prepared.editor);
                ui.sync_editor_tags();
                ui.apply_pending_search();
            }
        }
        JobResult::Metadata {
            value,
            sources,
            prepared_nodes,
            ..
        } => {
            if let Some(sources) = sources {
                if ui
                    .active_core()
                    .is_some_and(|r| r.instance.name == value_target_name(action))
                {
                    let name = value_target_name(action);
                    ui.node_sources_instance = Some(name.to_owned());
                    ui.node_sources = sources;
                    ui.node_drafts.retain(|_, d| {
                        d.editor.name != name || d.editor.is_dirty() || d.conflict
                    });
                }
            }
            if let Some(prepared) = prepared_nodes {
                merge_observation(ui, &prepared);
                let name = prepared.editor.name.clone();
                let source_path = prepared.editor.source_path.clone();
                if ui.page == crate::client::navigation::PROXIES
                    && ui.active_core().is_some_and(|r| r.instance.name == name)
                    && ui.active_node_source == source_path
                    && ui
                        .node_editor
                        .as_ref()
                        .is_none_or(|e| {
                            e.name == name
                                && !e.is_dirty()
                                && e.source_path == source_path
                        })
                {
                    ui.node_editor = Some(prepared.editor);
                }
            }
            value.apply(ui);
        }
        JobResult::Runtime { .. } => unreachable!(),
        JobResult::Logs(viewer) => {
            if crate::client::tui_log::source_name(&viewer.name).is_some() {
                if context.log_target_current {
                    ui.tui_viewer = Some(viewer);
                }
            } else if context.same {
                ui.active_log = Some(viewer.name.clone());
                ui.viewer = Some(viewer);
            }
        }
        JobResult::Diagnostics { mut view } => {
            if context.same {
                if std::mem::take(&mut ui.overlays.open_nettools) {
                    view.open_tools();
                }
                ui.overlays.diagnostics = Some(view);
            }
        }
        JobResult::Explanation(view) => {
            ui.rules.simulator.loading = false;
            ui.rules.simulator.error = None;
            ui.rules.simulator.result = Some(view.report.clone());
            if context.same {
                ui.overlays.explanation = Some(view);
            }
        }
        JobResult::Failed {
            observed, remedy, ..
        } => {
            match action {
                Action::PreviewImport(_) => {
                    ui.wizard.preview_loading = false;
                    ui.wizard.preview_error = Some(message.clone());
                }
                Action::ImportSource { .. } => {
                    ui.wizard.submitting = false;
                }
                Action::InspectConnection { .. } => {
                    ui.activity.inspect_loading = false;
                    ui.activity.inspect_error = Some(message.clone());
                }
                Action::InspectProfile(_) => {
                    ui.profiles.inspect_loading = false;
                    ui.profiles.inspect_error = Some(message.clone());
                }
                Action::DryRunSave { .. } => {
                    ui.rules.dry_run.in_flight = false;
                    ui.rules.dry_run.error = Some(message.clone());
                }
                Action::ConfigHistory(_) => {
                    ui.persistent_rollback.loading = false;
                    ui.persistent_rollback.error = Some(message.clone());
                }
                Action::Health(_) => {
                    ui.doctor.loading = false;
                    ui.doctor.error = Some(message.clone());
                }
                Action::ExplainRoute { .. } => {
                    ui.rules.simulator.loading = false;
                    ui.rules.simulator.error = Some(message.clone());
                }
                _ => {}
            }
            if let Some(remedy) = remedy {
                ui.prompt(Prompt::Remedy(remedy));
            }
            let has_conflict = observed.is_some();
            if let Some(observed) = observed {
                merge_observation(ui, &observed);
            }
            if matches!(action, Action::Logs(name) if crate::client::tui_log::source_name(name).is_some())
                && context.log_target_current
            {
                ui.tui_viewer = None;
            }
            if has_conflict
                && matches!(
                    action,
                    Action::Save { .. } | Action::SaveNodes { .. } | Action::SaveRouting { .. }
                )
            {
                let (scope, path) = match action {
                    Action::SaveNodes { path, .. } => (EditorScope::Nodes, path.clone()),
                    Action::SaveRouting { .. } => (EditorScope::Routing, None),
                    _ => (EditorScope::Config, None),
                };
                ui.prompt(Prompt::OverwriteConflict { scope, path });
            }
            let critical_mutation = matches!(
                action,
                Action::Save { .. }
                    | Action::SaveNodes { .. }
                    | Action::SaveRouting { .. }
                    | Action::SaveBundle { .. }
                    | Action::SplitInlineNodes { .. }
                    | Action::MigrateSubscriptions { .. }
                    | Action::AttachNodeFile { .. }
                    | Action::AddSubscriptionNodeFile { .. }
                    | Action::DetachNodeFile { .. }
                    | Action::ImportBundle { .. }
                    | Action::Start(_)
                    | Action::ForceStart(_)
                    | Action::Restart(_)
            );
            if (context.same || critical_mutation)
                && context.log_target_current
                && (!context.background || ui.prompt.is_none())
            {
                ui.notify_error(message.clone());
                return quit;
            }
        }
    }
    ui.message = message;
    ui.tasks.notice_result(&ui.message, failed);
    quit
}

pub fn action_description(action: &Action) -> String {
    let (label, name) = match action {
        Action::Logs(name) if name == "@tui" => ("TUI log", ""),
        Action::Logs(name) => ("Logs", name.as_str()),
        Action::Diagnostics(name) => ("Connectivity / Exit IP", name.as_str()),
        Action::Runtime { name, .. } | Action::TestGroupProgress { name, .. } => {
            ("Applying runtime change", name.as_str())
        }
        Action::PrepareElevation { name, .. } => {
            ("Enable TUN with administrator permission", name.as_str())
        }
        Action::CancelElevation { name, .. } => ("Cancel TUN elevation", name.as_str()),
        Action::WaitElevation { name, .. } => ("Wait for the elevated core", name.as_str()),
        Action::ExplainRoute { name, .. } => ("Route explanation", name.as_str()),
        Action::InspectConnection { name, .. } => ("Inspect connection", name.as_str()),
        Action::InspectProfile(name) => ("Inspect profile", name.as_str()),
        Action::PreviewImport(_) => ("Preview import", ""),
        Action::ImportSource { name, .. } => ("Import nodes", name.as_str()),
        Action::AddRule { name, .. } => ("Add rule", name.as_str()),
        Action::MoveRule { name, .. } => ("Move rule", name.as_str()),
        Action::UpdateRule { name, .. } => ("Update rule", name.as_str()),
        Action::DeleteRule { name, .. } => ("Delete rule", name.as_str()),
        Action::DryRunSave { name, .. } => ("Validate changes", name.as_str()),
        Action::ConfigHistory(name) => ("Config history", name.as_str()),
        Action::Rollback { name, .. } => ("Rollback config", name.as_str()),
        Action::Health(name) => ("Health check", name.as_str()),
        Action::ApplyFix { name, .. } => ("Apply fix", name.as_str()),
        Action::DualExitProbe { name, .. } => ("Dual exit probe", name.as_str()),
        Action::ClearLatch => ("Clear diagnostic latch", ""),
        Action::ReallocatePortAndConnect { name, .. } => ("Reallocate port", name.as_str()),
        Action::Create { name } => ("Create", name.as_str()),
        Action::Add(instance) => ("Add", instance.name.as_str()),
        Action::Start(name) | Action::Connect { name, .. } => ("Connect", name.as_str()),
        Action::ActivateProfile { name, .. } => ("Activate profile", name.as_str()),
        Action::SetAutoStart { name, .. } => ("Set auto-start", name.as_str()),
        Action::ForceStart(name) => ("Force start", name.as_str()),
        Action::Stop(name) | Action::Disconnect(name) => ("Disconnect", name.as_str()),
        Action::Restart(name) => ("Restart", name.as_str()),
        Action::Reload(name) => ("Reload", name.as_str()),
        Action::Validate(name) => ("Validate", name.as_str()),
        Action::Read(name) => ("Edit", name.as_str()),
        Action::ReadNodes { name, .. } => ("Nodes", name.as_str()),
        Action::ReadRouting(name) => ("Routing rules", name.as_str()),
        Action::Save { name, .. } => ("Save", name.as_str()),
        Action::SaveNodes { name, .. } => ("Save nodes", name.as_str()),
        Action::SaveRouting { name, .. } => ("Save routing rules", name.as_str()),
        Action::SaveBundle { name, .. } => ("Save bundle", name.as_str()),
        Action::SplitInlineNodes { name, .. } => ("Split inline outbounds", name.as_str()),
        Action::MigrateSubscriptions { name, .. } => {
            ("Migrate subscriptions to node files", name.as_str())
        }
        Action::AttachNodeFile { name, .. } => ("Attach external node file", name.as_str()),
        Action::AddSubscriptionNodeFile { name, .. } => {
            ("Add subscription node file", name.as_str())
        }
        Action::DetachNodeFile { name, .. } => ("Detach external node file", name.as_str()),
        Action::ImportBundle { name, .. } => ("Import profile bundle", name.as_str()),
        Action::UpdateSubscriptions(name) => ("Update subscriptions", name.as_str()),
        Action::Remove(name) => ("Remove", name.as_str()),
        Action::SetConfig(name, _) => ("Config path", name.as_str()),
        Action::CloneConfig(name, _) => ("Copy config", name.as_str()),
        Action::Shutdown => ("Stop all", ""),
        _ => ("Processing request", ""),
    };
    format!("{} {}", t(label), name).trim().to_owned()
}

pub(crate) fn update_listener_port(original: &str, listener: &str, new_port: u16) -> Result<String> {
    let mut doc: toml_edit::DocumentMut = original.parse().context("Invalid TOML configuration")?;
    let key = match listener {
        "socks5" | "socks5_listen" => "socks5_listen",
        "http" | "http_listen" => "http_listen",
        "mixed" | "mixed_listen" => "mixed_listen",
        other => other,
    };
    let current = doc
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("127.0.0.1:7890")
        .to_owned();
    let updated = if let Ok(mut addr) = current.parse::<std::net::SocketAddr>() {
        addr.set_port(new_port);
        addr.to_string()
    } else if let Some((host, _)) = current.rsplit_once(':') {
        format!("{host}:{new_port}")
    } else {
        format!("127.0.0.1:{new_port}")
    };
    doc[key] = toml_edit::value(updated);
    Ok(doc.to_string())
}

fn value_target_name(action: &Action) -> &str {
    match action {
        Action::UpdateSubscriptions(name) => name.as_str(),
        _ => "",
    }
}

fn sanitize_node_stem(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with(['-', '_']) {
        out.pop();
    }
    if out.len() > 48 {
        out.truncate(48);
        while out.ends_with(['-', '_']) {
            out.pop();
        }
    }
    if out.is_empty() {
        "imported".to_owned()
    } else {
        out
    }
}

fn reserved_node_file_names(
    core_stem: &str,
    base_dir: &std::path::Path,
    core_doc: Option<&toml_edit::DocumentMut>,
) -> std::collections::HashSet<String> {
    let mut reserved = std::collections::HashSet::new();
    reserved.insert(format!("{core_stem}.nodes.toml"));
    if let Some(doc) = core_doc {
        if let Some(arr) = doc.get("node_files").and_then(toml_edit::Item::as_array) {
            for entry in arr.iter().filter_map(|v| v.as_str()) {
                if let Some(name) = std::path::Path::new(entry)
                    .file_name()
                    .and_then(|s| s.to_str())
                {
                    reserved.insert(name.to_owned());
                }
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(base_dir) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                reserved.insert(name.to_owned());
            }
        }
    }
    reserved
}

fn push_node_file_entry(
    doc: &mut toml_edit::DocumentMut,
    base_dir: &std::path::Path,
    entry: &str,
    resolved: &std::path::Path,
) -> Result<()> {
    let list = match doc.as_table_mut().get_mut("node_files") {
        Some(toml_edit::Item::Value(toml_edit::Value::Array(arr))) => arr,
        Some(_) => anyhow::bail!("node_files is not an array"),
        None => {
            doc.as_table_mut().insert(
                "node_files",
                toml_edit::Item::Value(toml_edit::Value::Array(toml_edit::Array::new())),
            );
            doc.as_table_mut()
                .get_mut("node_files")
                .and_then(toml_edit::Item::as_array_mut)
                .unwrap()
        }
    };
    let already = list.iter().filter_map(|v| v.as_str()).any(|item| {
        item == entry || astra_model::config::resolve(base_dir, item) == resolved
    });
    anyhow::ensure!(!already, "Node file is already attached");
    list.push(entry);
    Ok(())
}

fn load_subscription_overlay(
    target_path: &std::path::Path,
) -> Option<astra_model::config::subscription::SubscriptionOverlayCache> {
    let root = astra_platform::storage::runtime_root().ok()?;
    let runtime = astra_platform::storage::runtime_path_in(&root, target_path, "subscriptions").ok()?;
    let cache_path = if runtime.exists() {
        runtime
    } else {
        target_path.with_extension("subscription-cache.json")
    };
    let bytes = std::fs::read(cache_path).ok()?;
    let cache: astra_model::config::subscription::SubscriptionOverlayCache =
        serde_json::from_slice(&bytes).ok()?;
    (cache.version == astra_model::config::subscription::SubscriptionOverlayCache::VERSION)
        .then_some(cache)
}

#[cfg(test)]
#[path = "test/operations_thread_test.rs"]
mod thread_tests;
