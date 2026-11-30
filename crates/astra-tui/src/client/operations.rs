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
    kind: Kind,
    rows: Vec<Row>,
    details: HashMap<String, InstanceDetails>,
    drafts: HashMap<String, drafts::Draft>,
    routing_drafts: HashMap<String, drafts::Draft>,
    metadata_name: Option<String>,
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
            let kind = ui
                .rows
                .iter()
                .find(|r| r.instance.name == editor.name)
                .map_or(ui.kind, |r| r.instance.kind);
            let draft = drafts::Draft {
                path,
                kind,
                editor: editor.clone(),
                conflict: old.is_some_and(|d| d.conflict),
                observed_disk: old.and_then(|d| d.observed_disk.clone()),
            };
            drafts.insert(key, draft);
        }
        let mut routing_drafts = ui.routing_drafts.clone();
        if let Some(editor) = &ui.rule_editor {
            let (key, path) = ui.routing_draft_key(&editor.name);
            let old = routing_drafts.get(&key);
            let draft = drafts::Draft {
                path,
                kind: Kind::Core,
                editor: editor.clone(),
                conflict: old.is_some_and(|d| d.conflict),
                observed_disk: old.and_then(|d| d.observed_disk.clone()),
            };
            routing_drafts.insert(key, draft);
        }
        Self {
            notify: ui.notify.clone(),
            kind: ui.kind,
            rows: ui.rows.clone(),
            details: ui.details.clone(),
            drafts,
            routing_drafts,
            metadata_name: ui.active_editor().map(|e| e.name.clone()),
            log_settings: ui.log_settings.clone(),
            state_dir: ui.state_dir.clone(),
        }
    }
    fn target(&self, name: &str) -> MetadataTarget {
        let row = self.rows.iter().find(|row| row.instance.name == name);
        MetadataTarget {
            name: name.into(),
            kind: row.map_or(self.kind, |r| r.instance.kind),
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
                saved.editor = Editor::new_config(name, disk, Some(saved.kind));
                saved.conflict = false;
                saved.observed_disk = None;
                return DocumentReady {
                    editor: saved.editor.clone(),
                    kind: saved.kind,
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
                kind: saved.kind,
                observation: Some((key, saved)),
                message,
            }
        } else {
            DocumentReady {
                editor: Editor::new_config(name, disk, Some(target.kind)),
                observation: None,
                kind: target.kind,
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
                    kind: Kind::Core,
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
                kind: Kind::Core,
                observation: Some((key, saved)),
                message,
            }
        } else {
            DocumentReady {
                editor: Editor::new_routing(name, disk),
                observation: None,
                kind: Kind::Core,
                message: String::new(),
            }
        }
    }
}

pub struct DocumentReady {
    pub editor: Editor,
    pub observation: Option<(String, drafts::Draft)>,
    kind: Kind,
    message: String,
}

#[derive(Clone)]
pub struct MetadataTarget {
    pub name: String,
    kind: Kind,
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
        let mut applied = false;
        if let Some(editor) = ui.editor.as_mut().filter(|e| e.name == self.target.name) {
            self.apply_editor(editor);
            applied = true;
        }
        if let Some(editor) = ui
            .rule_editor
            .as_mut()
            .filter(|e| e.name == self.target.name)
        {
            self.apply_editor(editor);
            applied = true;
        }
        if applied && self.unavailable {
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
    if target.kind == Kind::Core {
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
    }
    result
}
pub fn metadata_target(ui: &Client) -> Option<MetadataTarget> {
    let editor = ui.active_editor()?;
    let row = ui.rows.iter().find(|row| row.instance.name == editor.name);
    Some(MetadataTarget {
        name: editor.name.clone(),
        kind: row.map_or(ui.kind, |r| r.instance.kind),
        path: row.map(|r| r.instance.config.clone()).unwrap_or_default(),
        details: ui.details.get(&editor.name).cloned().unwrap_or_default(),
    })
}

pub enum JobResult {
    Done {
        message: String,
        rows: Option<RowsSnapshot>,
        quit: bool,
    },
    StaleSession {
        name: String,
        message: String,
    },
    Document {
        prepared: DocumentReady,
        binding: Option<RowsSnapshot>,
    },
    RoutingDocument {
        prepared: DocumentReady,
    },
    Metadata {
        value: Metadata,
        message: String,
    },
    Runtime {
        name: String,
        snapshot: astra_model::runtime::Snapshot,
        message: String,
    },
    Logs(logs::Viewer),
    Diagnostics {
        view: crate::client::diagnostics::View,
    },
    Explanation(crate::client::explanation::View),
    Failed {
        message: String,
        observed: Option<DocumentReady>,
    },
}
impl JobResult {
    pub fn failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }
    pub fn message(&self) -> String {
        match self {
            Self::Done { message, .. }
            | Self::StaleSession { message, .. }
            | Self::Metadata { message, .. }
            | Self::Runtime { message, .. }
            | Self::Failed { message, .. } => message.clone(),
            Self::Document { prepared, .. } | Self::RoutingDocument { prepared } => {
                prepared.message.clone()
            }
            _ => String::new(),
        }
    }
}
fn failure(error: impl std::fmt::Display) -> JobResult {
    JobResult::Failed {
        message: error.to_string(),
        observed: None,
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
    if let Action::Runtime { name, .. } | Action::WaitElevation { name, .. } = &action {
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
    Box::pin(perform_profile(socket, input, action, origin))
}

async fn resolve_core_target(
    socket: &std::path::Path,
    input: &OperationInput,
    name: &str,
) -> Result<(Option<u32>, PathBuf, Option<String>)> {
    let target = input.target(name);
    if let Some(control_socket) = target.details.control_socket {
        let pid = input
            .rows
            .iter()
            .find(|r| r.instance.name == name)
            .and_then(|r| r.pid);
        return Ok((pid, control_socket, target.details.boot_id));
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
        Action::Runtime {
            command: astra_model::runtime::Command::TestGroup(_),
            ..
        } => t("Group test started"),
        _ => t("Runtime updated; profile unchanged"),
    }
    .into();
    let result = match action {
        Action::WaitElevation { name, ticket } => wait_elevation(socket, name, ticket).await,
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
                        command,
                        expected_pid.or(pid),
                        boot_id.as_deref(),
                    )
                    .await
                }
                Err(error) => Err(error),
            }
        }
        _ => unreachable!(),
    };
    match result {
        Ok(snapshot) => JobResult::Runtime {
            name,
            snapshot,
            message,
        },
        Err(error) => failure(format!("{error:#}")),
    }
}

async fn perform_logs(
    socket: &std::path::Path,
    mut input: OperationInput,
    name: String,
) -> JobResult {
    // The legacy UI rows retain each instance's kind, while the server adapter
    // deliberately offers log reading without dynamic capture-level control.
    let server = !name.starts_with('@') && input.target(&name).kind == Kind::Server;
    let capture_supported = name == "@tui" || !server;
    let mut viewer = logs::Viewer::new(
        name.clone(),
        input.log_settings.remove(&name).unwrap_or_default(),
    );
    viewer = viewer.with_notify(input.notify.clone());
    viewer.set_capture_supported(capture_supported);
    let result: Result<()> = async {
        if capture_supported {
            viewer.capture_level = log_level(socket, &name).await?;
        }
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
        let source = match crate::client::tui_log::source_name(&name) {
            Some(source) => source.to_owned(),
            None if server => format!("server-{name}"),
            None => name.clone(),
        };
        let directory = astra_platform::log_sessions::session_dir(&state_dir, &source);
        let sessions = tokio::task::spawn_blocking({
            let state_dir = state_dir.clone();
            let source = source.clone();
            move || logs::list_sessions(&state_dir, &source)
        })
        .await
        .context("List log sessions")?;
        viewer.set_sessions(sessions, directory);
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
            Action::SaveRouting { name, .. } => {
                if let Ok(text) = routing_document(socket, name.clone()).await {
                    observed = Some(input.prepare_routing(name.clone(), text));
                    message.push_str("\nDraft retained. Overwrite disk or reload from disk.");
                }
            }
            _ => {}
        }
    }
    JobResult::Failed { message, observed }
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
            kind: i.kind,
            config: i.config.clone(),
        },
        Action::Create { name, kind } => C::Create {
            name: name.clone(),
            kind: *kind,
        },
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
                    }
                }
                Err(error) => return profile_failure(socket, &input, action, origin, error).await,
            },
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
                    core_link::explain_route(&control_socket, pid, boot_id.as_deref(), request).await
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
                Action::Start(n) | Action::Restart(n) | Action::Validate(n) => n.clone(),
                _ => String::new(),
            };
            match outcome {
                v2::StartOutcome::Started { message } => {
                    return JobResult::Done {
                        message,
                        rows: None,
                        quit: false,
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
        let message = match done_message(response) {
            Ok(message) => message,
            Err(error) => return profile_failure(socket, &input, action, origin, error).await,
        };
        match action {
            Action::Create { name, kind } => {
                input.kind = kind;
                if let Ok(snapshot) = instances(socket).await {
                    input.update_rows(&snapshot);
                    binding = Some(snapshot);
                }
                action = Action::Read(name);
                origin = None;
            }
            Action::Add(instance) => {
                input.kind = instance.kind;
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
            Action::UpdateSubscriptions(_) => {
                if let Some(name) = input.metadata_name.as_ref() {
                    return JobResult::Metadata {
                        value: metadata(socket, input.target(name)).await,
                        message,
                    };
                }
                return JobResult::Done {
                    message,
                    rows: None,
                    quit: false,
                };
            }
            Action::Shutdown => {
                return JobResult::Done {
                    message,
                    rows: None,
                    quit: true,
                }
            }
            Action::SetLogLevel { level, .. } => {
                return JobResult::Done {
                    message: tr!("记录级别已改为 {}，无需重启", level.as_str()),
                    rows: None,
                    quit: false,
                }
            }
            _ => {
                return JobResult::Done {
                    message,
                    rows: None,
                    quit: false,
                }
            }
        }
    }
}

pub fn merge_observation(ui: &mut Client, prepared: &DocumentReady) {
    let Some((key, observed)) = &prepared.observation else {
        return;
    };
    let routing = observed.editor.scope == EditorScope::Routing;
    let current_editor = if routing {
        ui.rule_editor.as_ref()
    } else {
        ui.editor.as_ref()
    };
    if current_editor
        .is_some_and(|e| e.name == observed.editor.name && e.original != observed.editor.original)
    {
        return;
    }
    let drafts = if routing {
        &mut ui.routing_drafts
    } else {
        &mut ui.drafts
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
            rows, quit: exit, ..
        } => {
            if let Some(reply) = rows {
                // The subscription owns live rows while jobs run; an older
                // command reply must not rewind a newer PID/state snapshot.
                if !context.background {
                    ui.update_rows(reply);
                }
            }
            if let Action::Remove(name) = action {
                if ui.active_profile.as_deref() == Some(name.as_str()) {
                    ui.active_profile = None;
                }
                if ui.rule_editor.as_ref().is_some_and(|e| e.name == *name) {
                    ui.rule_editor = None;
                }
                ui.routing_drafts.retain(|_, d| d.editor.name != *name);
            }
            quit = exit;
            if let Action::SetLogLevel { name, level } = action {
                if let Some(viewer) = ui.viewer.as_mut().filter(|v| v.name == *name) {
                    viewer.capture_changed(*level);
                }
            }
        }
        JobResult::StaleSession { name, .. } => {
            ui.prompt(Prompt::ForceStart(name));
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
                ui.kind = prepared.kind;
                if prepared.kind == Kind::Core
                    && matches!(action, Action::Create { .. } | Action::Add(_))
                {
                    ui.active_profile = Some(name.clone());
                }
                if let Some(index) = ui.rows.iter().position(|r| r.instance.name == name) {
                    ui.selected_profile = index;
                }
                ui.clear_editor_error();
                ui.editor = Some(prepared.editor);
                ui.apply_pending_search();
            } else {
                ui.overlays.ready_editors.insert(name, prepared.editor);
            }
        }
        JobResult::RoutingDocument { prepared } => {
            merge_observation(ui, &prepared);
            let name = prepared.editor.name.clone();
            if context.same
                && ui.page == crate::client::navigation::RULES
                && ui.kind == Kind::Core
                && ui.active_core().is_some_and(|r| r.instance.name == name)
                && (ui.rule_editor.is_none() || !context.background)
            {
                ui.rule_editor = Some(prepared.editor);
                ui.apply_pending_search();
            }
        }
        JobResult::Metadata { value, .. } => value.apply(ui),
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
            if context.same {
                ui.overlays.explanation = Some(view);
            }
        }
        JobResult::Failed { observed, .. } => {
            let has_conflict = observed.is_some();
            if let Some(observed) = observed {
                merge_observation(ui, &observed);
            }
            if matches!(action, Action::Logs(name) if crate::client::tui_log::source_name(name).is_some())
                && context.log_target_current
            {
                ui.tui_viewer = None;
            }
            if has_conflict && matches!(action, Action::Save { .. } | Action::SaveRouting { .. }) {
                ui.prompt(Prompt::OverwriteConflict {
                    routing: matches!(action, Action::SaveRouting { .. }),
                });
            }
            let critical_mutation = matches!(
                action,
                Action::Save { .. }
                    | Action::SaveRouting { .. }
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
        Action::Runtime { name, .. } => ("Applying runtime change", name.as_str()),
        Action::PrepareElevation { name, .. } => {
            ("Enable TUN with administrator permission", name.as_str())
        }
        Action::CancelElevation { name, .. } => ("Cancel TUN elevation", name.as_str()),
        Action::WaitElevation { name, .. } => ("Wait for the elevated core", name.as_str()),
        Action::ExplainRoute { name, .. } => ("Route explanation", name.as_str()),
        Action::Create { name, .. } => ("Create", name.as_str()),
        Action::Add(instance) => ("Add", instance.name.as_str()),
        Action::Start(name) => ("Start", name.as_str()),
        Action::ForceStart(name) => ("Force start", name.as_str()),
        Action::Stop(name) => ("Stop", name.as_str()),
        Action::Restart(name) => ("Restart", name.as_str()),
        Action::Reload(name) => ("Reload", name.as_str()),
        Action::Validate(name) => ("Validate", name.as_str()),
        Action::Read(name) => ("Edit", name.as_str()),
        Action::ReadRouting(name) => ("Routing rules", name.as_str()),
        Action::Save { name, .. } => ("Save", name.as_str()),
        Action::SaveRouting { name, .. } => ("Save routing rules", name.as_str()),
        Action::UpdateSubscriptions(name) => ("Update subscriptions", name.as_str()),
        Action::Remove(name) => ("Remove", name.as_str()),
        Action::SetConfig(name, _) => ("Config path", name.as_str()),
        Action::CloneConfig(name, _) => ("Copy config", name.as_str()),
        Action::Shutdown => ("Stop all", ""),
        _ => ("Processing request", ""),
    };
    format!("{} {}", t(label), name).trim().to_owned()
}

#[cfg(test)]
#[path = "test/operations_thread_test.rs"]
mod thread_tests;
