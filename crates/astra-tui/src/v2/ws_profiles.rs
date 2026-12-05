//! Workspace 4: Profiles & Configs (instances, node sources, subscriptions, YAML/share import, inline/external editor).
use crate::client::protocol::Row;
use crate::kit::TextInput;
use crate::v2::{
    action::{DocKind, KeyOutcome, UiCommand},
    i18n::tr,
    modals::{ConfirmAction, PromptTarget},
    state::AppState,
    theme::{display_width, format_bytes, format_duration, pad_display, truncate_display},
};
use astra_ipc::management::v2::{InstanceDetails, NodeSourceInfo, NodeSourceKind};
use astra_model::{recovery::RecoveryState, CoreKind};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
    Frame,
};
use std::path::{Path, PathBuf};

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusPane {
    #[default]
    Instances,
    Sources,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocTarget {
    #[default]
    Core,
    Routing,
    Nodes,
}

impl DocTarget {
    fn next(self) -> Self {
        match self {
            Self::Core => Self::Routing,
            Self::Routing => Self::Nodes,
            Self::Nodes => Self::Core,
        }
    }

    fn label(self, lang: crate::v2::i18n::Lang) -> &'static str {
        match self {
            Self::Core => tr(lang, "核心配置", "Core"),
            Self::Routing => tr(lang, "路由规则", "Routing"),
            Self::Nodes => tr(lang, "节点文件", "Nodes"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddStep {
    Path,
    Name,
}

#[derive(Clone)]
pub struct InlineAddState {
    pub step: AddStep,
    pub kind: CoreKind,
    pub path: TextInput,
    pub name: TextInput,
    pub error: Option<String>,
}

impl std::fmt::Debug for InlineAddState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InlineAddState")
            .field("step", &self.step)
            .field("kind", &self.kind)
            .field("path", &self.path.text)
            .field("name", &self.name.text)
            .field("error", &self.error)
            .finish()
    }
}

#[derive(Default)]
pub struct State {
    pub selected_instance: usize,
    pub selected_source: usize,
    pub selected_node: usize,
    pub filter_focused: bool,
    pub filter: TextInput,
    pub focus: FocusPane,
    pub doc_target: DocTarget,
    pub inline_add: Option<InlineAddState>,
    pub list_scroll: usize,
    pub source_scroll: usize,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("selected_instance", &self.selected_instance)
            .field("selected_source", &self.selected_source)
            .field("selected_node", &self.selected_node)
            .field("filter_focused", &self.filter_focused)
            .field("filter", &self.filter.text)
            .field("focus", &self.focus)
            .field("doc_target", &self.doc_target)
            .field("inline_add", &self.inline_add)
            .field("list_scroll", &self.list_scroll)
            .field("source_scroll", &self.source_scroll)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HitAction {
    SelectInstance(usize),
    SelectSource(usize),
    SelectDoc(DocTarget),
    ToggleRun,
    Reload,
    Restart,
    Validate,
    UpdateSubs,
    NewCore,
    NewServer,
    OpenAddInline,
    ImportConfig,
    ImportNodes,
    CloneConfig,
    EditBuiltin,
    EditExternalHint,
    SplitNodes,
    RemoveProfile,
}

#[derive(Clone, Debug)]
struct Hitbox {
    rect: Rect,
    action: HitAction,
}

const SHORTCUTS_ZH: &[(&str, &str)] = &[
    ("Enter/x", "启停"),
    ("r/R", "重载/重启"),
    ("v", "校验"),
    ("e/E", "编辑/$EDITOR"),
    ("i/I", "导入"),
    ("S", "更新订阅"),
    ("n/N/a", "新建/添加"),
    ("D", "删除"),
];

const SHORTCUTS_EN: &[(&str, &str)] = &[
    ("Enter/x", "Start/Stop"),
    ("r/R", "Reload/Restart"),
    ("v", "Validate"),
    ("e/E", "Edit/$EDITOR"),
    ("i/I", "Import"),
    ("S", "Update subs"),
    ("n/N/a", "New/Add"),
    ("D", "Remove"),
];

pub fn captures_text_input(app: &AppState) -> bool {
    app.profiles.filter_focused || app.profiles.inline_add.is_some()
}

pub fn shortcuts(app: &AppState) -> &'static [(&'static str, &'static str)] {
    match app.lang {
        crate::v2::i18n::Lang::En => SHORTCUTS_EN,
        _ => SHORTCUTS_ZH,
    }
}

fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

fn filtered_instance_indices(app: &AppState) -> Vec<usize> {
    let q = app.profiles.filter.text.trim().to_ascii_lowercase();
    if q.is_empty() {
        return (0..app.instances.len()).collect();
    }
    app.instances
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            let kind_str = match row.instance.kind {
                CoreKind::Core => "core",
                CoreKind::Server => "server",
            };
            row.instance.name.to_ascii_lowercase().contains(&q)
                || kind_str.contains(&q)
                || row.state.to_ascii_lowercase().contains(&q)
                || row
                    .instance
                    .config
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .contains(&q)
        })
        .map(|(idx, _)| idx)
        .collect()
}

fn resolved_selected_pos(app: &AppState, filtered: &[usize]) -> Option<usize> {
    if filtered.is_empty() {
        return None;
    }
    if let Some(active) = app.active_instance.as_deref() {
        if let Some(pos) = filtered
            .iter()
            .position(|&idx| app.instances[idx].instance.name == active)
        {
            return Some(pos);
        }
    }
    Some(app.profiles.selected_instance.min(filtered.len() - 1))
}

fn selected_row_and_details<'a>(
    app: &'a AppState,
    filtered: &[usize],
) -> Option<(usize, &'a Row, Option<&'a InstanceDetails>)> {
    let pos = resolved_selected_pos(app, filtered)?;
    let row = app.instances.get(filtered[pos])?;
    let details = app.instance_details.get(&row.instance.name);
    Some((pos, row, details))
}

fn selected_node_source_path(app: &AppState) -> Option<PathBuf> {
    if app.node_sources.is_empty() {
        return None;
    }
    let idx = app.profiles.selected_source.min(app.node_sources.len() - 1);
    app.node_sources.get(idx).map(|s| s.path.clone())
}

fn select_instance_pos(app: &mut AppState, filtered: &[usize], pos: usize) {
    let Some(&raw_idx) = filtered.get(pos) else {
        return;
    };
    let Some(row) = app.instances.get(raw_idx).cloned() else {
        return;
    };
    app.profiles.selected_instance = pos;
    let name = row.instance.name;
    let kind = row.instance.kind;
    let changed_instance = app.active_instance.as_deref() != Some(name.as_str());
    if changed_instance {
        app.select_instance(name);
    } else {
        app.send(UiCommand::SelectInstance(name.clone()));
        app.send(UiCommand::LoadCoreDoc {
            instance: name.clone(),
        });
        if kind == CoreKind::Core {
            app.send(UiCommand::LoadNodeSources {
                instance: name.clone(),
            });
            app.send(UiCommand::LoadNodeTags {
                instance: name.clone(),
            });
            app.send(UiCommand::LoadSubscriptionNodes { instance: name });
        }
    }
}

fn ensure_active_row(app: &AppState) -> Option<Row> {
    let filtered = filtered_instance_indices(app);
    if let Some((_, row, _)) = selected_row_and_details(app, &filtered) {
        return Some(row.clone());
    }
    app.active_instance_ref()
        .cloned()
        .or_else(|| app.instances.first().cloned())
}

fn require_selected_row(app: &mut AppState) -> Option<Row> {
    let row = ensure_active_row(app);
    if row.is_none() {
        app.set_toast(
            false,
            tr(app.lang, "当前没有可用的实例配置", "No profile selected"),
        );
    }
    row
}

fn set_doc_target(app: &mut AppState, target: DocTarget) {
    let is_core = app
        .active_kind()
        .is_some_and(|kind| kind == CoreKind::Core);
    let next = if is_core { target } else { DocTarget::Core };
    app.profiles.doc_target = next;
    let Some(instance) = app.active_instance_name().map(str::to_owned) else {
        return;
    };
    match next {
        DocTarget::Core => {
            let need_load = app
                .loaded_doc
                .as_ref()
                .is_none_or(|d| d.instance != instance || !matches!(d.kind, DocKind::Core));
            if need_load {
                app.send(UiCommand::LoadCoreDoc { instance });
            }
        }
        DocTarget::Routing => {
            let need_load = app
                .routing_doc
                .as_ref()
                .is_none_or(|d| d.instance != instance);
            if need_load {
                app.send(UiCommand::LoadRoutingDoc { instance });
            }
        }
        DocTarget::Nodes => {
            let path = selected_node_source_path(app);
            let need_load = app.loaded_doc.as_ref().is_none_or(|d| {
                d.instance != instance
                    || !matches!(
                        &d.kind,
                        DocKind::Nodes(p) if path.is_none() || p.as_ref() == path.as_ref()
                    )
            });
            if need_load {
                app.send(UiCommand::LoadNodesDoc { instance, path });
            }
        }
    }
}

fn open_builtin_editor(app: &mut AppState) {
    let Some(row) = require_selected_row(app) else {
        return;
    };
    let inst = row.instance.name;
    let target = if row.instance.kind == CoreKind::Core {
        app.profiles.doc_target
    } else {
        DocTarget::Core
    };
    match target {
        DocTarget::Core => {
            if let Some(doc) = app
                .loaded_doc
                .as_ref()
                .filter(|d| d.instance == inst && matches!(d.kind, DocKind::Core))
                .cloned()
            {
                app.open_text_editor(doc);
                return;
            }
            if let Some(doc) = app
                .loaded_doc
                .as_ref()
                .filter(|d| d.instance == inst)
                .cloned()
            {
                app.open_text_editor(doc);
                return;
            }
            app.send(UiCommand::LoadCoreDoc { instance: inst });
            app.set_toast(
                true,
                tr(
                    app.lang,
                    "正在加载核心配置，请稍后再按 e 打开",
                    "Loading core config; press e once loaded",
                ),
            );
        }
        DocTarget::Routing => {
            if let Some(doc) = app
                .routing_doc
                .as_ref()
                .filter(|d| d.instance == inst)
                .cloned()
            {
                app.open_text_editor(doc);
                return;
            }
            app.send(UiCommand::LoadRoutingDoc { instance: inst });
            app.set_toast(
                true,
                tr(
                    app.lang,
                    "正在加载路由配置，请稍后再按 e 打开",
                    "Loading routing config; press e once loaded",
                ),
            );
        }
        DocTarget::Nodes => {
            let path = selected_node_source_path(app);
            if let Some(doc) = app
                .loaded_doc
                .as_ref()
                .filter(|d| {
                    d.instance == inst
                        && matches!(
                            &d.kind,
                            DocKind::Nodes(p) if path.is_none() || p.as_ref() == path.as_ref()
                        )
                })
                .cloned()
            {
                app.open_text_editor(doc);
                return;
            }
            app.send(UiCommand::LoadNodesDoc {
                instance: inst,
                path,
            });
            app.set_toast(
                true,
                tr(
                    app.lang,
                    "正在加载节点文件，请稍后再按 e 打开",
                    "Loading nodes config; press e once loaded",
                ),
            );
        }
    }
}

fn open_external_editor(app: &mut AppState) -> KeyOutcome {
    let Some(row) = require_selected_row(app) else {
        return KeyOutcome::Handled;
    };
    let inst = row.instance.name;
    let target = if row.instance.kind == CoreKind::Core {
        app.profiles.doc_target
    } else {
        DocTarget::Core
    };
    match target {
        DocTarget::Core => {
            if let Some(doc) = app
                .loaded_doc
                .as_ref()
                .filter(|d| d.instance == inst && matches!(d.kind, DocKind::Core))
                .cloned()
            {
                return KeyOutcome::OpenExternalEditor {
                    path: doc.path,
                    instance: doc.instance,
                    kind: doc.kind,
                    draft_text: Some(doc.text),
                    original: Some(doc.original),
                };
            }
            KeyOutcome::OpenExternalEditor {
                path: row.instance.config,
                instance: inst,
                kind: DocKind::Core,
                draft_text: None,
                original: None,
            }
        }
        DocTarget::Routing => {
            if let Some(doc) = app
                .routing_doc
                .as_ref()
                .filter(|d| d.instance == inst)
                .cloned()
            {
                return KeyOutcome::OpenExternalEditor {
                    path: doc.path,
                    instance: doc.instance,
                    kind: doc.kind,
                    draft_text: Some(doc.text),
                    original: Some(doc.original),
                };
            }
            app.send(UiCommand::LoadRoutingDoc { instance: inst });
            app.set_toast(
                true,
                tr(
                    app.lang,
                    "正在解析路由文件路径，请稍后再试",
                    "Resolving routing path; press E once loaded",
                ),
            );
            KeyOutcome::Handled
        }
        DocTarget::Nodes => {
            let path = selected_node_source_path(app);
            if let Some(doc) = app
                .loaded_doc
                .as_ref()
                .filter(|d| {
                    d.instance == inst
                        && matches!(
                            &d.kind,
                            DocKind::Nodes(p) if path.is_none() || p.as_ref() == path.as_ref()
                        )
                })
                .cloned()
            {
                return KeyOutcome::OpenExternalEditor {
                    path: doc.path,
                    instance: doc.instance,
                    kind: doc.kind,
                    draft_text: Some(doc.text),
                    original: Some(doc.original),
                };
            }
            if let Some(node_path) = path {
                return KeyOutcome::OpenExternalEditor {
                    path: node_path.clone(),
                    instance: inst,
                    kind: DocKind::Nodes(Some(node_path)),
                    draft_text: None,
                    original: None,
                };
            }
            app.send(UiCommand::LoadNodesDoc {
                instance: inst,
                path: None,
            });
            app.set_toast(
                true,
                tr(
                    app.lang,
                    "正在解析节点文件路径，请稍后再试",
                    "Resolving nodes path; press E once loaded",
                ),
            );
            KeyOutcome::Handled
        }
    }
}

fn trigger_toggle_run(app: &mut AppState) {
    let Some(row) = require_selected_row(app) else {
        return;
    };
    let instance = row.instance.name;
    if row.pid.is_some() {
        app.send(UiCommand::StopInstance { instance });
    } else {
        app.send(UiCommand::StartInstance { instance });
    }
}

fn trigger_reload(app: &mut AppState) {
    if let Some(row) = require_selected_row(app) {
        app.send(UiCommand::ReloadInstance {
            instance: row.instance.name,
        });
    }
}

fn trigger_restart(app: &mut AppState) {
    if let Some(row) = require_selected_row(app) {
        app.send(UiCommand::RestartInstance {
            instance: row.instance.name,
        });
    }
}

fn trigger_validate(app: &mut AppState) {
    if let Some(row) = require_selected_row(app) {
        app.send(UiCommand::ValidateInstance {
            instance: row.instance.name,
        });
    }
}

fn trigger_update_subs(app: &mut AppState) {
    let Some(row) = require_selected_row(app) else {
        return;
    };
    if row.instance.kind != CoreKind::Core {
        app.set_toast(
            false,
            tr(
                app.lang,
                "仅 Core 实例支持订阅更新",
                "Subscriptions apply to Core profiles only",
            ),
        );
        return;
    }
    app.send(UiCommand::UpdateSubscriptions {
        instance: row.instance.name,
    });
}

fn open_create_prompt(app: &mut AppState, kind: CoreKind) {
    let l = app.lang;
    let (title, hint) = match kind {
        CoreKind::Core => (
            tr(l, "新建 Core 实例", "Create Core Profile"),
            tr(
                l,
                "输入新实例名称（例如 proxy-hk）",
                "Enter profile name (e.g. proxy-hk)",
            ),
        ),
        CoreKind::Server => (
            tr(l, "新建 Server 实例", "Create Server Profile"),
            tr(
                l,
                "输入服务端实例名称（例如 relay-us）",
                "Enter server profile name (e.g. relay-us)",
            ),
        ),
    };
    app.open_input_prompt(title, hint, "", PromptTarget::CreateInstance { kind });
}

fn open_inline_add(app: &mut AppState) {
    app.profiles.filter_focused = false;
    app.profiles.inline_add = Some(InlineAddState {
        step: AddStep::Path,
        kind: CoreKind::Core,
        path: TextInput::default(),
        name: TextInput::default(),
        error: None,
    });
}

fn open_import_config(app: &mut AppState) {
    let Some(row) = require_selected_row(app) else {
        return;
    };
    let l = app.lang;
    app.open_input_prompt(
        format!(
            "{} ({})",
            tr(l, "导入配置 / 订阅", "Import Config / Subscription"),
            row.instance.name
        ),
        tr(
            l,
            "输入 YAML 文件路径、订阅 URL 或分享链接",
            "Enter Mihomo YAML path, subscription URL, or share link",
        ),
        "",
        PromptTarget::ImportConfig {
            instance: row.instance.name,
        },
    );
}

fn open_import_nodes(app: &mut AppState) {
    let Some(row) = require_selected_row(app) else {
        return;
    };
    if row.instance.kind != CoreKind::Core {
        app.set_toast(
            false,
            tr(
                app.lang,
                "仅 Core 实例支持导入节点",
                "Node import applies to Core profiles only",
            ),
        );
        return;
    }
    let l = app.lang;
    let target_path = selected_node_source_path(app);
    let target_label = target_path
        .as_ref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or(".nodes.toml");
    app.open_input_prompt(
        format!(
            "{} ({} -> {target_label})",
            tr(l, "追加节点", "Import Nodes"),
            row.instance.name
        ),
        tr(
            l,
            "输入节点文件路径或分享链接（追加到节点源）",
            "Enter node file path or share link (appends to node source)",
        ),
        "",
        PromptTarget::ImportNodes {
            instance: row.instance.name,
            path: target_path,
            replace: false,
        },
    );
}

fn open_clone_config(app: &mut AppState) {
    let Some(row) = require_selected_row(app) else {
        return;
    };
    let l = app.lang;
    let suggested = row
        .instance
        .config
        .with_file_name(format!("{}-copy.toml", row.instance.name));
    app.open_input_prompt(
        format!(
            "{} ({})",
            tr(l, "克隆配置文件", "Clone Config"),
            row.instance.name
        ),
        tr(l, "输入目标 TOML 文件路径", "Enter destination TOML path"),
        suggested.display().to_string(),
        PromptTarget::CloneConfig {
            instance: row.instance.name,
        },
    );
}

fn open_set_config_path(app: &mut AppState) {
    let Some(row) = require_selected_row(app) else {
        return;
    };
    let l = app.lang;
    app.open_input_prompt(
        format!(
            "{} ({})",
            tr(l, "更改配置文件路径", "Set Config Path"),
            row.instance.name
        ),
        tr(
            l,
            "输入新的现有 TOML 配置文件路径",
            "Enter new existing TOML config path",
        ),
        row.instance.config.display().to_string(),
        PromptTarget::SetConfigPath {
            instance: row.instance.name,
        },
    );
}

fn trigger_split_inline_nodes(app: &mut AppState) {
    let Some(row) = require_selected_row(app) else {
        return;
    };
    if row.instance.kind != CoreKind::Core {
        app.set_toast(
            false,
            tr(
                app.lang,
                "仅 Core 实例支持拆分内联节点",
                "Splitting inline nodes applies to Core profiles only",
            ),
        );
        return;
    }
    app.send(UiCommand::SplitInlineNodes {
        instance: row.instance.name,
    });
}

fn open_remove_confirm(app: &mut AppState) {
    let Some(row) = require_selected_row(app) else {
        return;
    };
    let l = app.lang;
    let instance = row.instance.name;
    let body = format!(
        "{} \"{instance}\"?\n\n{}",
        tr(l, "确认移除配置档", "Remove profile"),
        tr(
            l,
            "这会从管理器注销该实例（不会删除磁盘上的独立配置文件，运行中实例将被停止）。",
            "This unregisters the profile from the manager (running instance will be stopped).",
        )
    );
    app.open_confirm(
        format!("{} ({instance})", tr(l, "移除配置档", "Remove Profile")),
        body,
        ConfirmAction::Command(UiCommand::RemoveInstance { instance }),
        true,
    );
}

fn handle_inline_add_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    let Some(mut inline) = app.profiles.inline_add.take() else {
        return KeyOutcome::Ignored;
    };
    let mut keep = true;
    let mut submit_cmd: Option<UiCommand> = None;

    match key.code {
        KeyCode::Esc => {
            keep = false;
        }
        KeyCode::Tab => {
            inline.kind = match inline.kind {
                CoreKind::Core => CoreKind::Server,
                CoreKind::Server => CoreKind::Core,
            };
        }
        KeyCode::BackTab if inline.step == AddStep::Name => {
            inline.step = AddStep::Path;
            inline.error = None;
        }
        KeyCode::Enter => match inline.step {
            AddStep::Path => {
                let raw_path = inline.path.text.trim();
                if raw_path.is_empty() {
                    inline.error = Some(
                        tr(app.lang, "请输入配置文件路径", "Config file path is required").into(),
                    );
                } else {
                    if inline.name.text.trim().is_empty() {
                        let stem = Path::new(raw_path)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("profile");
                        inline.name = TextInput::new(stem.to_owned());
                    }
                    inline.step = AddStep::Name;
                    inline.error = None;
                }
            }
            AddStep::Name => {
                let raw_path = inline.path.text.trim().to_owned();
                let raw_name = inline.name.text.trim().to_owned();
                if raw_path.is_empty() {
                    inline.step = AddStep::Path;
                    inline.error = Some(
                        tr(app.lang, "请输入配置文件路径", "Config file path is required").into(),
                    );
                } else if raw_name.is_empty() {
                    inline.error = Some(
                        tr(app.lang, "实例名称不能为空", "Instance name is required").into(),
                    );
                } else {
                    submit_cmd = Some(UiCommand::AddInstance {
                        name: raw_name,
                        kind: inline.kind,
                        config: PathBuf::from(raw_path),
                    });
                    keep = false;
                }
            }
        },
        _ => {
            inline.error = None;
            match inline.step {
                AddStep::Path => inline.path.key(key),
                AddStep::Name => inline.name.key(key),
            }
        }
    }

    if keep {
        app.profiles.inline_add = Some(inline);
    }
    if let Some(cmd) = submit_cmd {
        app.send(cmd);
    }
    KeyOutcome::Handled
}

fn handle_filter_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    match key.code {
        KeyCode::Esc => {
            app.profiles.filter = TextInput::default();
            app.profiles.filter_focused = false;
            app.profiles.selected_instance = 0;
            app.profiles.list_scroll = 0;
            KeyOutcome::Handled
        }
        KeyCode::Enter => {
            app.profiles.filter_focused = false;
            KeyOutcome::Handled
        }
        _ => {
            app.profiles.filter.key(key);
            app.profiles.selected_instance = 0;
            app.profiles.list_scroll = 0;
            KeyOutcome::Handled
        }
    }
}

pub fn paste_text(app: &mut AppState, text: &str) {
    if let Some(inline) = &mut app.profiles.inline_add {
        inline.error = None;
        match inline.step {
            AddStep::Path => inline.path.insert(text),
            AddStep::Name => inline.name.insert(text),
        }
        return;
    }
    if app.profiles.filter_focused {
        app.profiles.filter.insert(text);
        app.profiles.selected_instance = 0;
        app.profiles.list_scroll = 0;
    }
}

pub fn handle_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    if app.profiles.inline_add.is_some() {
        return handle_inline_add_key(app, key);
    }
    if app.profiles.filter_focused {
        return handle_filter_key(app, key);
    }
    if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
        return KeyOutcome::Ignored;
    }

    let filtered = filtered_instance_indices(app);
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            match app.profiles.focus {
                FocusPane::Instances => {
                    if !filtered.is_empty() {
                        let cur = resolved_selected_pos(app, &filtered).unwrap_or(0);
                        let next = cur.saturating_sub(1);
                        select_instance_pos(app, &filtered, next);
                    }
                }
                FocusPane::Sources => {
                    if !app.node_sources.is_empty() {
                        app.profiles.selected_source =
                            app.profiles.selected_source.saturating_sub(1);
                    }
                }
            }
            KeyOutcome::Handled
        }
        KeyCode::Down | KeyCode::Char('j') => {
            match app.profiles.focus {
                FocusPane::Instances => {
                    if !filtered.is_empty() {
                        let cur = resolved_selected_pos(app, &filtered).unwrap_or(0);
                        let next = (cur + 1).min(filtered.len() - 1);
                        select_instance_pos(app, &filtered, next);
                    }
                }
                FocusPane::Sources => {
                    if !app.node_sources.is_empty() {
                        app.profiles.selected_source =
                            (app.profiles.selected_source + 1).min(app.node_sources.len() - 1);
                    }
                }
            }
            KeyOutcome::Handled
        }
        KeyCode::Tab | KeyCode::Left | KeyCode::Right | KeyCode::Char('h') => {
            if !app.node_sources.is_empty() && app.active_kind() == Some(CoreKind::Core) {
                app.profiles.focus = match app.profiles.focus {
                    FocusPane::Instances => FocusPane::Sources,
                    FocusPane::Sources => FocusPane::Instances,
                };
            } else {
                app.profiles.focus = FocusPane::Instances;
            }
            KeyOutcome::Handled
        }
        KeyCode::Enter => {
            if app.profiles.focus == FocusPane::Sources && !app.node_sources.is_empty() {
                set_doc_target(app, DocTarget::Nodes);
            } else {
                trigger_toggle_run(app);
            }
            KeyOutcome::Handled
        }
        KeyCode::Char('x') => {
            trigger_toggle_run(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('r') => {
            trigger_reload(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('R') => {
            trigger_restart(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('v') => {
            trigger_validate(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('S') => {
            trigger_update_subs(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('n') => {
            open_create_prompt(app, CoreKind::Core);
            KeyOutcome::Handled
        }
        KeyCode::Char('N') => {
            open_create_prompt(app, CoreKind::Server);
            KeyOutcome::Handled
        }
        KeyCode::Char('a') => {
            open_inline_add(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('i') => {
            open_import_config(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('I') => {
            open_import_nodes(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('c') => {
            open_clone_config(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('p') => {
            open_set_config_path(app);
            KeyOutcome::Handled
        }
        KeyCode::Delete | KeyCode::Char('D') => {
            open_remove_confirm(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('d') => {
            let next = app.profiles.doc_target.next();
            set_doc_target(app, next);
            KeyOutcome::Handled
        }
        KeyCode::Char('e') => {
            open_builtin_editor(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('E') => open_external_editor(app),
        KeyCode::Char('X') => {
            trigger_split_inline_nodes(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('/') => {
            app.profiles.filter_focused = true;
            KeyOutcome::Handled
        }
        KeyCode::Esc if !app.profiles.filter.text.is_empty() => {
            app.profiles.filter = TextInput::default();
            app.profiles.selected_instance = 0;
            app.profiles.list_scroll = 0;
            KeyOutcome::Handled
        }
        _ => KeyOutcome::Ignored,
    }
}

struct LayoutPlan {
    inline_rect: Option<Rect>,
    left_rect: Rect,
    right_rect: Rect,
    left_inner: Rect,
    left_list_rect: Rect,
    right_inner: Rect,
    inspector_rect: Rect,
    sources_rect: Option<Rect>,
    subs_rect: Option<Rect>,
    doc_pills: Vec<(Rect, DocTarget)>,
    action_pills: Vec<(Rect, HitAction, String, Style)>,
    list_start: usize,
    source_start: usize,
}

fn push_pill(
    pills: &mut Vec<(Rect, HitAction, String, Style)>,
    cursor_x: &mut u16,
    cursor_y: &mut u16,
    bounds: Rect,
    label: String,
    style: Style,
    action: HitAction,
) {
    let w = display_width(&label) as u16;
    if w == 0 || bounds.width == 0 || bounds.height == 0 {
        return;
    }
    let max_x = bounds.x.saturating_add(bounds.width);
    if *cursor_x > bounds.x && cursor_x.saturating_add(w) > max_x {
        *cursor_x = bounds.x;
        *cursor_y = cursor_y.saturating_add(1);
    }
    if *cursor_y >= bounds.y.saturating_add(bounds.height) {
        return;
    }
    let avail = max_x.saturating_sub(*cursor_x) as usize;
    let clipped = truncate_display(&label, avail);
    let cw = display_width(&clipped) as u16;
    if cw == 0 {
        return;
    }
    pills.push((Rect::new(*cursor_x, *cursor_y, cw, 1), action, clipped, style));
    *cursor_x = cursor_x.saturating_add(cw + 1);
}

fn build_layout(app: &AppState, area: Rect) -> (LayoutPlan, Vec<Hitbox>) {
    let t = &app.theme;
    let l = app.lang;
    let mut hitboxes = Vec::new();

    let (inline_rect, main_rect) = if app.profiles.inline_add.is_some() && area.height >= 8 {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(1)])
            .split(area);
        (Some(rows[0]), rows[1])
    } else {
        (None, area)
    };

    let (left_rect, right_rect) = if main_rect.width >= 64 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(36), Constraint::Percentage(64)])
            .split(main_rect);
        (cols[0], cols[1])
    } else {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
            .split(main_rect);
        (rows[0], rows[1])
    };

    let filtered = filtered_instance_indices(app);
    let selected_pos = resolved_selected_pos(app, &filtered);
    let left_inner = Block::default().borders(Borders::ALL).inner(left_rect);
    let has_filter_row = app.profiles.filter_focused || !app.profiles.filter.text.is_empty();
    let left_list_rect = if has_filter_row && left_inner.height >= 2 {
        Rect::new(
            left_inner.x,
            left_inner.y.saturating_add(1),
            left_inner.width,
            left_inner.height.saturating_sub(1),
        )
    } else {
        left_inner
    };

    let list_view_h = (left_list_rect.height as usize).max(1);
    let mut list_start = app.profiles.list_scroll;
    if let Some(pos) = selected_pos {
        if pos < list_start {
            list_start = pos;
        } else if pos >= list_start + list_view_h {
            list_start = pos + 1 - list_view_h;
        }
    } else {
        list_start = 0;
    }
    for visible_row in 0..left_list_rect.height as usize {
        let pos = list_start + visible_row;
        if pos < filtered.len() {
            hitboxes.push(Hitbox {
                rect: Rect::new(
                    left_list_rect.x,
                    left_list_rect.y.saturating_add(visible_row as u16),
                    left_list_rect.width,
                    1,
                ),
                action: HitAction::SelectInstance(pos),
            });
        }
    }

    let right_inner = Block::default().borders(Borders::ALL).inner(right_rect);
    let is_core = selected_row_and_details(app, &filtered)
        .is_some_and(|(_, r, _)| r.instance.kind == CoreKind::Core);

    let action_rows = if right_inner.width >= 56 { 2 } else { 3 };
    let mut doc_pills = Vec::new();
    let mut action_pills = Vec::new();
    let mut sources_rect = None;
    let mut subs_rect = None;
    let mut source_start = 0usize;
    let mut inspector_rect = right_inner;

    if right_inner.height >= 6 && right_inner.width >= 12 {
        let action_h = action_rows.min(right_inner.height.saturating_sub(3));
        let right_parts = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(3), Constraint::Length(action_h)])
            .split(right_inner);

        inspector_rect = right_parts[0];
        let action_area = right_parts[1];

        if inspector_rect.height >= 4 {
            let doc_y = inspector_rect.y.saturating_add(2);
            let mut dx = inspector_rect.x;
            let targets: &[DocTarget] = if is_core {
                &[DocTarget::Core, DocTarget::Routing, DocTarget::Nodes]
            } else {
                &[DocTarget::Core]
            };
            for &tg in targets {
                let label = format!(" {} ", tg.label(l));
                let w = display_width(&label) as u16;
                if dx.saturating_add(w) <= inspector_rect.x.saturating_add(inspector_rect.width) {
                    let r = Rect::new(dx, doc_y, w, 1);
                    doc_pills.push((r, tg));
                    hitboxes.push(Hitbox {
                        rect: r,
                        action: HitAction::SelectDoc(tg),
                    });
                    dx = dx.saturating_add(w + 1);
                }
            }
        }

        if is_core && inspector_rect.height >= 10 {
            let body_top = inspector_rect.y.saturating_add(7);
            let body_h = inspector_rect
                .y
                .saturating_add(inspector_rect.height)
                .saturating_sub(body_top);
            if body_h >= 4 {
                let desired_src = (app.node_sources.len().max(1) as u16).saturating_add(1);
                let src_h = desired_src.min((body_h / 2).max(2));
                let sr = Rect::new(inspector_rect.x, body_top, inspector_rect.width, src_h);
                sources_rect = Some(sr);
                let rem_y = body_top.saturating_add(src_h);
                let rem_h = body_h.saturating_sub(src_h);
                if rem_h > 0 {
                    subs_rect = Some(Rect::new(inspector_rect.x, rem_y, inspector_rect.width, rem_h));
                }

                let src_list_h = src_h.saturating_sub(1) as usize;
                let sel_src = app
                    .profiles
                    .selected_source
                    .min(app.node_sources.len().saturating_sub(1));
                source_start = app.profiles.source_scroll;
                if sel_src < source_start {
                    source_start = sel_src;
                } else if src_list_h > 0 && sel_src >= source_start + src_list_h {
                    source_start = sel_src + 1 - src_list_h;
                }
                for row_off in 0..src_list_h {
                    let idx = source_start + row_off;
                    if idx < app.node_sources.len() {
                        hitboxes.push(Hitbox {
                            rect: Rect::new(
                                sr.x,
                                sr.y.saturating_add(1 + row_off as u16),
                                sr.width,
                                1,
                            ),
                            action: HitAction::SelectSource(idx),
                        });
                    }
                }
            }
        }

        let is_running = selected_row_and_details(app, &filtered)
            .is_some_and(|(_, r, _)| r.pid.is_some());
        let run_label = if is_running {
            tr(l, "[Enter 停止]", "[Enter Stop]")
        } else {
            tr(l, "[Enter 启动]", "[Enter Start]")
        };
        let run_style = if is_running {
            t.danger_style()
        } else {
            t.success_style()
        };

        let defs: Vec<(&str, Style, HitAction)> = vec![
            (run_label, run_style, HitAction::ToggleRun),
            (tr(l, "[r 重载]", "[r Reload]"), t.accent_style(), HitAction::Reload),
            (tr(l, "[R 重启]", "[R Restart]"), t.text_style(), HitAction::Restart),
            (tr(l, "[v 校验]", "[v Validate]"), t.info_style(), HitAction::Validate),
            (tr(l, "[e 编辑]", "[e Edit]"), t.accent_style(), HitAction::EditBuiltin),
            (tr(l, "[E 外部]", "[E $EDITOR]"), t.text_style(), HitAction::EditExternalHint),
            (tr(l, "[n +Core]", "[n +Core]"), t.text_style(), HitAction::NewCore),
            (tr(l, "[N +Server]", "[N +Server]"), t.text_style(), HitAction::NewServer),
            (tr(l, "[a 添加]", "[a Add]"), t.text_style(), HitAction::OpenAddInline),
            (tr(l, "[i 导入]", "[i Import]"), t.text_style(), HitAction::ImportConfig),
            (tr(l, "[I +节点]", "[I +Nodes]"), t.text_style(), HitAction::ImportNodes),
            (tr(l, "[S 更新订阅]", "[S Subs]"), t.info_style(), HitAction::UpdateSubs),
            (tr(l, "[c 克隆]", "[c Clone]"), t.muted_style(), HitAction::CloneConfig),
            (tr(l, "[X 拆分节点]", "[X Split]"), t.muted_style(), HitAction::SplitNodes),
            (tr(l, "[D 移除]", "[D Remove]"), t.danger_style(), HitAction::RemoveProfile),
        ];

        let mut ax = action_area.x;
        let mut ay = action_area.y;
        for (lbl, st, act) in defs {
            push_pill(
                &mut action_pills,
                &mut ax,
                &mut ay,
                action_area,
                lbl.to_owned(),
                st,
                act,
            );
        }
        for (rect, act, _, _) in &action_pills {
            hitboxes.push(Hitbox {
                rect: *rect,
                action: act.clone(),
            });
        }
    }

    (
        LayoutPlan {
            inline_rect,
            left_rect,
            right_rect,
            left_inner,
            left_list_rect,
            right_inner,
            inspector_rect,
            sources_rect,
            subs_rect,
            doc_pills,
            action_pills,
            list_start,
            source_start,
        },
        hitboxes,
    )
}

pub fn render(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    if area.width < 16 || area.height < 6 {
        return;
    }
    let (plan, _) = build_layout(app, area);
    if let (Some(inline_area), Some(inline)) = (plan.inline_rect, &app.profiles.inline_add) {
        render_inline_add(app, frame, inline_area, inline);
    }
    render_left_pane(app, frame, &plan);
    render_right_pane(app, frame, &plan);
}

fn render_inline_add(
    app: &AppState,
    frame: &mut Frame<'_>,
    area: Rect,
    inline: &InlineAddState,
) {
    let t = &app.theme;
    let l = app.lang;
    let step_lbl = match inline.step {
        AddStep::Path => tr(l, "1/2 配置路径", "1/2 Config Path"),
        AddStep::Name => tr(l, "2/2 实例名称", "2/2 Profile Name"),
    };
    let kind_lbl = match inline.kind {
        CoreKind::Core => "Core",
        CoreKind::Server => "Server",
    };
    let title = format!(
        " {} · {step_lbl} [{kind_lbl}] ",
        tr(l, "添加现有配置", "Add Existing Config")
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(t.border_style(true))
        .style(t.surface_style())
        .title(Line::from(title).style(t.title_style(true)));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let active_text = match inline.step {
        AddStep::Path => &inline.path.text,
        AddStep::Name => &inline.name.text,
    };
    let hint = if let Some(err) = &inline.error {
        Span::styled(format!("  ! {err}"), t.danger_style())
    } else {
        Span::styled(
            tr(
                l,
                "  (Tab 切换 Core/Server · Enter 下一步/提交 · Esc 取消)",
                "  (Tab Core/Server · Enter Next/Add · Esc Cancel)",
            ),
            t.muted_style(),
        )
    };
    let avail_text = (inner.width as usize).saturating_sub(4);
    let clipped = truncate_display(active_text, avail_text.min(48));
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("› ", t.accent_style()),
            Span::styled(clipped, t.text_style()),
            Span::styled("█", t.accent_style()),
            hint,
        ])),
        inner,
    );
}

fn render_left_pane(app: &AppState, frame: &mut Frame<'_>, plan: &LayoutPlan) {
    let t = &app.theme;
    let l = app.lang;
    let filtered = filtered_instance_indices(app);
    let selected_pos = resolved_selected_pos(app, &filtered);
    let focused = app.profiles.focus == FocusPane::Instances && app.profiles.inline_add.is_none();

    let count_label = if filtered.len() == app.instances.len() {
        format!("{}", app.instances.len())
    } else {
        format!("{}/{}", filtered.len(), app.instances.len())
    };
    let title = format!(
        " {} ({}) ",
        tr(l, "4 · 配置档", "4 · Profiles"),
        count_label
    );
    let block = t.panel_block(title, focused);
    frame.render_widget(block, plan.left_rect);

    if plan.left_inner.width < 4 || plan.left_inner.height == 0 {
        return;
    }

    if app.profiles.filter_focused || !app.profiles.filter.text.is_empty() {
        let filter_rect = Rect::new(plan.left_inner.x, plan.left_inner.y, plan.left_inner.width, 1);
        let cursor = if app.profiles.filter_focused { "█" } else { "" };
        let line = Line::from(vec![
            Span::styled("/ ", t.accent_style()),
            Span::styled(&app.profiles.filter.text, t.text_style()),
            Span::styled(cursor, t.accent_style()),
        ]);
        frame.render_widget(
            Paragraph::new(line).style(t.surface_alt_style()),
            filter_rect,
        );
    }

    if filtered.is_empty() {
        let msg = if app.instances.is_empty() {
            tr(
                l,
                "暂无配置档。\n按 n 新建 Core · N 新建 Server · a 添加现有配置。",
                "No profiles yet.\nPress n (Core), N (Server), or a (Add config).",
            )
        } else {
            tr(
                l,
                "无匹配配置档（按 Esc 清空筛选）。",
                "No matching profiles (Esc to clear filter).",
            )
        };
        frame.render_widget(
            Paragraph::new(msg)
                .style(t.muted_style())
                .wrap(Wrap { trim: true }),
            plan.left_list_rect,
        );
        return;
    }

    let width = plan.left_list_rect.width as usize;
    let view_h = plan.left_list_rect.height as usize;
    let mut lines = Vec::with_capacity(view_h);
    for (offset, &raw_idx) in filtered
        .iter()
        .enumerate()
        .skip(plan.list_start)
        .take(view_h)
    {
        let row = &app.instances[raw_idx];
        let details = app.instance_details.get(&row.instance.name);
        let selected = selected_pos == Some(offset);
        let running = row.pid.is_some();

        let dot = if running { "●" } else { "○" };
        let kind_tag = match row.instance.kind {
            CoreKind::Core => "Core",
            CoreKind::Server => "Srv",
        };
        let mod_mark = if row.changed { "*" } else { "" };
        let err_mark = if details.is_some_and(|d| d.config_unavailable) {
            "!"
        } else {
            ""
        };
        let right_meta = if let Some(pid) = row.pid {
            format!("#{pid} {}", format_duration(row.uptime))
        } else {
            tr(l, "已停止", "stopped").to_owned()
        };

        let meta_w = display_width(&right_meta);
        let fixed_left = 2 + 2 + kind_tag.len() + mod_mark.len() + err_mark.len() + 2;
        let show_meta = width > fixed_left + meta_w + 4;
        let name_budget = if show_meta {
            width.saturating_sub(fixed_left + meta_w)
        } else {
            width.saturating_sub(fixed_left)
        }
        .max(4);
        let name_str = truncate_display(&row.instance.name, name_budget);

        if selected {
            let mut full = format!(" {dot} {name_str} [{kind_tag}]{mod_mark}{err_mark}");
            if show_meta {
                let cur_w = display_width(&full);
                let pad = width.saturating_sub(cur_w + meta_w + 1);
                full.push_str(&" ".repeat(pad));
                full.push_str(&right_meta);
                full.push(' ');
            }
            lines.push(Line::styled(pad_display(&full, width), t.selection_style()));
        } else {
            let dot_style = if running {
                t.success_style()
            } else {
                t.muted_style()
            };
            let mut spans = vec![
                Span::styled(format!(" {dot} "), dot_style),
                Span::styled(name_str, t.text_style()),
                Span::styled(format!(" [{kind_tag}]"), t.muted_style()),
            ];
            if !mod_mark.is_empty() {
                spans.push(Span::styled(mod_mark, t.warning_style()));
            }
            if !err_mark.is_empty() {
                spans.push(Span::styled(err_mark, t.danger_style()));
            }
            if show_meta {
                let used: usize = spans.iter().map(|s| display_width(s.content.as_ref())).sum();
                let pad = width.saturating_sub(used + meta_w + 1);
                if pad > 0 {
                    spans.push(Span::raw(" ".repeat(pad)));
                }
                spans.push(Span::styled(format!("{right_meta} "), t.muted_style()));
            }
            lines.push(Line::from(spans));
        }
    }
    frame.render_widget(Paragraph::new(lines), plan.left_list_rect);
}

fn render_right_pane(app: &AppState, frame: &mut Frame<'_>, plan: &LayoutPlan) {
    let t = &app.theme;
    let l = app.lang;
    let filtered = filtered_instance_indices(app);
    let selected = selected_row_and_details(app, &filtered);
    let focused = app.profiles.focus == FocusPane::Sources;

    let title = match selected {
        Some((_, row, _)) => format!(
            " {} · {} ",
            tr(l, "配置检查器", "Inspector"),
            truncate_display(&row.instance.name, 22)
        ),
        None => format!(" {} ", tr(l, "配置检查器", "Inspector")),
    };
    let block = t.panel_block(title, focused);
    frame.render_widget(block, plan.right_rect);

    if plan.right_inner.width < 12 || plan.right_inner.height < 4 {
        return;
    }

    let Some((_, row, details)) = selected else {
        frame.render_widget(
            Paragraph::new(tr(
                l,
                "从左侧选择配置档，或按 n/N 新建、a 添加、i 导入。",
                "Select a profile on the left, or press n/N to create, a to add, i to import.",
            ))
            .style(t.muted_style())
            .wrap(Wrap { trim: true }),
            plan.inspector_rect,
        );
        render_action_bar(frame, plan);
        return;
    };

    let width = plan.inspector_rect.width as usize;
    let is_core = row.instance.kind == CoreKind::Core;

    // Row 0: Status + Kind + PID + Uptime + Flags
    let mut header_spans = vec![
        if row.pid.is_some() {
            Span::styled(
                format!(" ● {} ", tr(l, "运行中", "Running")),
                t.badge_running(),
            )
        } else {
            Span::styled(
                format!(" ○ {} ", tr(l, "已停止", "Stopped")),
                t.badge_stopped(),
            )
        },
        Span::raw(" "),
        Span::styled(
            match row.instance.kind {
                CoreKind::Core => "Core",
                CoreKind::Server => "Server",
            },
            t.accent_style(),
        ),
    ];
    if let Some(pid) = row.pid {
        header_spans.push(Span::styled(
            format!(" · PID {pid} · {}", format_duration(row.uptime)),
            t.text_style(),
        ));
    }
    if details.is_some_and(|d| d.auto_start) {
        header_spans.push(Span::styled(
            format!(" · {}", tr(l, "自启", "AutoStart")),
            t.info_style(),
        ));
    }
    if row.changed {
        header_spans.push(Span::styled(
            format!(" · *{}", tr(l, "配置已变更", "Modified")),
            t.warning_style(),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(header_spans)),
        Rect::new(plan.inspector_rect.x, plan.inspector_rect.y, plan.inspector_rect.width, 1),
    );

    // Row 1: Config Path
    if plan.inspector_rect.height >= 2 {
        let path_str = row.instance.config.display().to_string();
        let prefix = tr(l, "配置路径: ", "Config: ");
        let unavail = if details.is_some_and(|d| d.config_unavailable) {
            tr(l, " [不可用]", " [Unavailable]")
        } else {
            ""
        };
        let budget = width
            .saturating_sub(display_width(prefix) + display_width(unavail))
            .max(6);
        let mut spans = vec![
            Span::styled(prefix, t.muted_style()),
            Span::styled(truncate_display(&path_str, budget), t.text_style()),
        ];
        if !unavail.is_empty() {
            spans.push(Span::styled(unavail, t.danger_style()));
        }
        frame.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(
                plan.inspector_rect.x,
                plan.inspector_rect.y.saturating_add(1),
                plan.inspector_rect.width,
                1,
            ),
        );
    }

    // Row 2: Document selector pills + loaded document summary
    if plan.inspector_rect.height >= 3 {
        let active_target = if is_core {
            app.profiles.doc_target
        } else {
            DocTarget::Core
        };
        let mut used_w = 0u16;
        for (rect, tg) in &plan.doc_pills {
            let active = *tg == active_target;
            let label = format!(" {} ", tg.label(l));
            frame.render_widget(
                Paragraph::new(Line::styled(label, t.pill_style(active))),
                *rect,
            );
            used_w = rect.x.saturating_add(rect.width).saturating_sub(plan.inspector_rect.x) + 1;
        }
        let summary_x = plan.inspector_rect.x.saturating_add(used_w);
        let summary_w = plan
            .inspector_rect
            .x
            .saturating_add(plan.inspector_rect.width)
            .saturating_sub(summary_x);
        if summary_w >= 8 {
            let doc_summary = active_doc_summary(app, &row.instance.name, active_target);
            frame.render_widget(
                Paragraph::new(Line::styled(
                    truncate_display(&doc_summary, summary_w as usize),
                    t.muted_style(),
                )),
                Rect::new(
                    summary_x,
                    plan.inspector_rect.y.saturating_add(2),
                    summary_w,
                    1,
                ),
            );
        }
    }

    // Rows 3..6: Details, Listeners, Outbounds/Rules, Recovery/Validation status
    if plan.inspector_rect.height >= 4 {
        let detail_top = plan.inspector_rect.y.saturating_add(3);
        let detail_max_y = plan
            .sources_rect
            .map(|r| r.y)
            .unwrap_or_else(|| plan.inspector_rect.y.saturating_add(plan.inspector_rect.height));
        let detail_h = detail_max_y.saturating_sub(detail_top);
        if detail_h > 0 {
            let detail_lines = build_detail_lines(app, row, details, width);
            frame.render_widget(
                Paragraph::new(detail_lines).wrap(Wrap { trim: true }),
                Rect::new(plan.inspector_rect.x, detail_top, plan.inspector_rect.width, detail_h),
            );
        }
    }

    // Core Node Sources & Subscriptions sections
    if let Some(sr) = plan.sources_rect {
        render_node_sources(app, frame, sr, plan.source_start);
    }
    if let Some(sub_rect) = plan.subs_rect {
        render_subscriptions_and_tags(app, frame, sub_rect);
    }

    render_action_bar(frame, plan);
}

fn active_doc_summary(app: &AppState, instance: &str, target: DocTarget) -> String {
    let l = app.lang;
    match target {
        DocTarget::Core => match &app.loaded_doc {
            Some(d) if d.instance == instance && matches!(d.kind, DocKind::Core) => {
                let name = d
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("core.toml");
                format!("{name} ({}B · e/E)", d.text.len())
            }
            _ => tr(l, "按 d 切换 · e 编辑 · E 外部", "d cycle · e edit · E $EDITOR").into(),
        },
        DocTarget::Routing => match &app.routing_doc {
            Some(d) if d.instance == instance => {
                let name = d
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(".routing.toml");
                format!("{name} ({}B · e/E)", d.text.len())
            }
            _ => match &app.routing_doc_error {
                Some(err) => err.clone(),
                None => tr(l, "按 e 加载并编辑路由", "Press e to load/edit routing").into(),
            },
        },
        DocTarget::Nodes => match &app.loaded_doc {
            Some(d) if d.instance == instance && matches!(d.kind, DocKind::Nodes(_)) => {
                let name = d
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(".nodes.toml");
                let ro = if d.writable { "" } else { " [RO]" };
                format!("{name}{ro} ({}B · e/E)", d.text.len())
            }
            _ => tr(l, "按 e 加载节点文档", "Press e to load nodes doc").into(),
        },
    }
}

fn build_detail_lines(
    app: &AppState,
    row: &Row,
    details: Option<&InstanceDetails>,
    width: usize,
) -> Vec<Line<'static>> {
    let t = &app.theme;
    let l = app.lang;
    let mut lines = Vec::new();

    if let Some(d) = details {
        let listeners = if d.listeners.is_empty() {
            "-".to_owned()
        } else {
            d.listeners.join(", ")
        };
        lines.push(Line::from(vec![
            Span::styled(tr(l, "监听端口: ", "Listeners: "), t.muted_style()),
            Span::styled(
                truncate_display(&listeners, width.saturating_sub(12)),
                t.text_style(),
            ),
        ]));

        if row.instance.kind == CoreKind::Core {
            let modes = if d.modes.is_empty() {
                "-".to_owned()
            } else {
                d.modes.join("/")
            };
            lines.push(Line::from(vec![
                Span::styled(tr(l, "出站/规则: ", "Outbounds/Rules: "), t.muted_style()),
                Span::styled(
                    format!(
                        "{} / {}  ·  {}: {}  ·  {}: {}",
                        d.outbound_count,
                        d.rules,
                        tr(l, "日志", "Log"),
                        d.log_level.as_str(),
                        tr(l, "模式", "Modes"),
                        modes
                    ),
                    t.text_style(),
                ),
            ]));
        } else if let Some(srv) = &d.server_status {
            let up = srv.upload.parse::<u64>().map(format_bytes).unwrap_or_else(|_| srv.upload.clone());
            let down = srv.download.parse::<u64>().map(format_bytes).unwrap_or_else(|_| srv.download.clone());
            lines.push(Line::from(vec![
                Span::styled(tr(l, "服务端统计: ", "Server stats: "), t.muted_style()),
                Span::styled(
                    format!(
                        "active {} · accepted {} · rejected {} · ↑{} ↓{}",
                        srv.active, srv.accepted, srv.rejected, up, down
                    ),
                    t.text_style(),
                ),
            ]));
        }

        if let Some(notice) = &d.network_recovery {
            let st_style = match notice.state {
                RecoveryState::Recovered => t.success_style(),
                RecoveryState::Pending => t.warning_style(),
                RecoveryState::Conflict => t.danger_style(),
            };
            lines.push(Line::from(vec![
                Span::styled(tr(l, "网络恢复: ", "Recovery: "), t.muted_style()),
                Span::styled(
                    truncate_display(&notice.message, width.saturating_sub(12)),
                    st_style,
                ),
            ]));
        } else if let Some(err) = &app.core_error {
            lines.push(Line::from(vec![
                Span::styled(tr(l, "状态提示: ", "Status: "), t.muted_style()),
                Span::styled(
                    truncate_display(err, width.saturating_sub(10)),
                    t.danger_style(),
                ),
            ]));
        } else {
            let mut caps = Vec::new();
            if d.diagnostics_supported {
                caps.push("diag");
            }
            if d.subscription_nodes_supported {
                caps.push("subs");
            }
            if d.explanation_supported {
                caps.push("explain");
            }
            if d.elevation_supported {
                caps.push("elev");
            }
            let cap_str = if caps.is_empty() {
                tr(l, "配置校验就绪", "Ready").to_owned()
            } else {
                caps.join(" · ")
            };
            lines.push(Line::from(vec![
                Span::styled(tr(l, "能力支持: ", "Capabilities: "), t.muted_style()),
                Span::styled(cap_str, t.info_style()),
            ]));
        }
    } else {
        lines.push(Line::styled(
            tr(
                l,
                "尚未收到实例详细信息；按 v 校验配置。",
                "Waiting for instance details; press v to validate config.",
            ),
            t.muted_style(),
        ));
    }

    lines
}

fn render_node_sources(app: &AppState, frame: &mut Frame<'_>, rect: Rect, start: usize) {
    let t = &app.theme;
    let l = app.lang;
    let focused = app.profiles.focus == FocusPane::Sources;
    let header_style = if focused { t.accent_style() } else { t.title_style(false) };
    let focus_hint = if focused {
        tr(l, " [已聚焦 · ↑/↓ 选择 · Enter 打开]", " [Focused · ↑/↓ · Enter]")
    } else {
        tr(l, " [Tab 聚焦]", " [Tab focus]")
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                format!(
                    "{} ({})",
                    tr(l, "节点源文件", "Node Sources"),
                    app.node_sources.len()
                ),
                header_style,
            ),
            Span::styled(focus_hint, t.muted_style()),
        ])),
        Rect::new(rect.x, rect.y, rect.width, 1),
    );

    let list_h = rect.height.saturating_sub(1) as usize;
    if list_h == 0 {
        return;
    }
    let list_rect = Rect::new(rect.x, rect.y.saturating_add(1), rect.width, list_h as u16);

    if app.node_sources.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                tr(
                    l,
                    "  无外部/伴随节点源（可按 X 拆分内联节点，或按 I 导入节点）",
                    "  No node sources (press X to split inline outbounds, or I to import)",
                ),
                t.muted_style(),
            )),
            list_rect,
        );
        return;
    }

    let width = list_rect.width as usize;
    let selected_idx = app
        .profiles
        .selected_source
        .min(app.node_sources.len().saturating_sub(1));
    let mut lines = Vec::with_capacity(list_h);
    for (idx, src) in app
        .node_sources
        .iter()
        .enumerate()
        .skip(start)
        .take(list_h)
    {
        lines.push(format_node_source_line(
            app,
            src,
            idx == selected_idx && focused,
            idx == selected_idx,
            width,
        ));
    }
    frame.render_widget(Paragraph::new(lines), list_rect);
}

fn format_node_source_line(
    app: &AppState,
    src: &NodeSourceInfo,
    focused_selected: bool,
    selected: bool,
    width: usize,
) -> Line<'static> {
    let t = &app.theme;
    let l = app.lang;
    let kind_badge = match src.kind {
        NodeSourceKind::Companion => tr(l, "伴随", "Companion"),
        NodeSourceKind::External => tr(l, "外部", "External"),
    };
    let flags = format!(
        "{}{}",
        if src.writable { "" } else { " [RO]" },
        if src.exists { "" } else { " [Missing]" }
    );
    let count = format!(
        "{} {}",
        src.outbound_count,
        tr(l, "节点", "nodes")
    );
    let prefix = if selected { "▸ " } else { "  " };
    let fixed = display_width(prefix) + display_width(kind_badge) + 3 + display_width(&count) + display_width(&flags) + 3;
    let name = truncate_display(&src.relative_or_name, width.saturating_sub(fixed).max(6));
    let full_text = format!("{prefix}[{kind_badge}] {name} · {count}{flags}");
    if focused_selected {
        Line::styled(pad_display(&full_text, width), t.selection_style())
    } else if !src.exists {
        Line::styled(truncate_display(&full_text, width), t.warning_style())
    } else if selected {
        Line::styled(truncate_display(&full_text, width), t.accent_style())
    } else {
        Line::styled(truncate_display(&full_text, width), t.text_style())
    }
}

fn render_subscriptions_and_tags(app: &AppState, frame: &mut Frame<'_>, rect: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let width = rect.width as usize;
    let mut lines = Vec::new();

    if !app.subscription_nodes.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(
                format!(
                    "{} ({})",
                    tr(l, "订阅分组", "Subscriptions"),
                    app.subscription_nodes.len()
                ),
                t.title_style(false),
            ),
            Span::styled(
                tr(l, "  [S 更新]", "  [S update]"),
                t.muted_style(),
            ),
        ]));
        for (sub_name, sub) in app.subscription_nodes.iter().take(rect.height as usize) {
            let tag_preview = if sub.tags.is_empty() {
                "-".to_owned()
            } else {
                let shown: Vec<&str> = sub.tags.iter().take(3).map(String::as_str).collect();
                if sub.tags.len() > 3 {
                    format!("{} +{}", shown.join(", "), sub.tags.len() - 3)
                } else {
                    shown.join(", ")
                }
            };
            let entry = format!(
                "  • {} ({}) — {}",
                sub_name,
                sub.tags.len(),
                tag_preview
            );
            lines.push(Line::styled(
                truncate_display(&entry, width),
                t.text_style(),
            ));
        }
    }

    if !app.node_tags.is_empty() && lines.len() < rect.height as usize {
        let preview: Vec<&str> = app.node_tags.iter().take(6).map(String::as_str).collect();
        let more = if app.node_tags.len() > 6 {
            format!(" +{}", app.node_tags.len() - 6)
        } else {
            String::new()
        };
        let line = format!(
            "{} ({}): {}{}",
            tr(l, "全部节点标签", "Node tags"),
            app.node_tags.len(),
            preview.join(", "),
            more
        );
        lines.push(Line::styled(truncate_display(&line, width), t.muted_style()));
    } else if lines.is_empty() {
        lines.push(Line::styled(
            tr(
                l,
                "暂无订阅节点数据 · 按 S 更新订阅或 i 导入分享链接/YAML",
                "No subscription nodes · Press S to update subs or i to import YAML/links",
            ),
            t.muted_style(),
        ));
    }

    frame.render_widget(Paragraph::new(lines), rect);
}

fn render_action_bar(frame: &mut Frame<'_>, plan: &LayoutPlan) {
    for (rect, _, label, style) in &plan.action_pills {
        frame.render_widget(
            Paragraph::new(Line::styled(label.as_str(), *style)),
            *rect,
        );
    }
}

pub fn handle_mouse(app: &mut AppState, mouse: MouseEvent, area: Rect) -> bool {
    if area.width < 16 || area.height < 6 {
        return false;
    }
    if app.profiles.inline_add.is_some() {
        return false;
    }

    let (plan, hitboxes) = build_layout(app, area);
    let filtered = filtered_instance_indices(app);

    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            for hb in hitboxes.iter().rev() {
                if rect_contains(hb.rect, mouse.column, mouse.row) {
                    execute_hit(app, &filtered, hb.action.clone());
                    return true;
                }
            }
            if rect_contains(plan.left_rect, mouse.column, mouse.row) {
                app.profiles.focus = FocusPane::Instances;
                return true;
            }
            if plan
                .sources_rect
                .is_some_and(|sr| rect_contains(sr, mouse.column, mouse.row))
            {
                app.profiles.focus = FocusPane::Sources;
                return true;
            }
            false
        }
        MouseEventKind::ScrollUp => {
            if rect_contains(plan.left_rect, mouse.column, mouse.row) && !filtered.is_empty() {
                let cur = resolved_selected_pos(app, &filtered).unwrap_or(0);
                select_instance_pos(app, &filtered, cur.saturating_sub(1));
                return true;
            }
            if plan
                .sources_rect
                .is_some_and(|sr| rect_contains(sr, mouse.column, mouse.row))
                && !app.node_sources.is_empty()
            {
                app.profiles.selected_source = app.profiles.selected_source.saturating_sub(1);
                return true;
            }
            false
        }
        MouseEventKind::ScrollDown => {
            if rect_contains(plan.left_rect, mouse.column, mouse.row) && !filtered.is_empty() {
                let cur = resolved_selected_pos(app, &filtered).unwrap_or(0);
                let next = (cur + 1).min(filtered.len() - 1);
                select_instance_pos(app, &filtered, next);
                return true;
            }
            if plan
                .sources_rect
                .is_some_and(|sr| rect_contains(sr, mouse.column, mouse.row))
                && !app.node_sources.is_empty()
            {
                app.profiles.selected_source =
                    (app.profiles.selected_source + 1).min(app.node_sources.len() - 1);
                return true;
            }
            false
        }
        _ => false,
    }
}

fn execute_hit(app: &mut AppState, filtered: &[usize], action: HitAction) {
    match action {
        HitAction::SelectInstance(pos) => {
            app.profiles.focus = FocusPane::Instances;
            select_instance_pos(app, filtered, pos);
        }
        HitAction::SelectSource(idx) => {
            app.profiles.focus = FocusPane::Sources;
            app.profiles.selected_source = idx;
            set_doc_target(app, DocTarget::Nodes);
        }
        HitAction::SelectDoc(tg) => set_doc_target(app, tg),
        HitAction::ToggleRun => trigger_toggle_run(app),
        HitAction::Reload => trigger_reload(app),
        HitAction::Restart => trigger_restart(app),
        HitAction::Validate => trigger_validate(app),
        HitAction::UpdateSubs => trigger_update_subs(app),
        HitAction::NewCore => open_create_prompt(app, CoreKind::Core),
        HitAction::NewServer => open_create_prompt(app, CoreKind::Server),
        HitAction::OpenAddInline => open_inline_add(app),
        HitAction::ImportConfig => open_import_config(app),
        HitAction::ImportNodes => open_import_nodes(app),
        HitAction::CloneConfig => open_clone_config(app),
        HitAction::EditBuiltin => open_builtin_editor(app),
        HitAction::EditExternalHint => {
            app.set_toast(
                true,
                tr(
                    app.lang,
                    "请按 Shift+E 打开外部 $EDITOR",
                    "Press Shift+E to launch external $EDITOR",
                ),
            );
        }
        HitAction::SplitNodes => trigger_split_inline_nodes(app),
        HitAction::RemoveProfile => open_remove_confirm(app),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::protocol::{Instance, Row};
    use crate::v2::{
        action::{BackendEvent, LoadedDoc, WorkspaceTab},
        modals::ModalState,
        shell,
    };
    use astra_model::SubscriptionNodes;
    use ratatui::{backend::TestBackend, Terminal};
    use std::collections::{BTreeMap, HashMap};
    use tokio::sync::mpsc;

    fn make_app() -> (AppState, mpsc::Receiver<UiCommand>) {
        let (tx, rx) = mpsc::channel(256);
        let context = crate::windows::Context {
            executable: PathBuf::from("astra-tui"),
            home: PathBuf::from("state"),
            config: PathBuf::from("config"),
            bin: PathBuf::from("bin"),
            language: crate::i18n::Language::English,
        };
        let mut app = AppState::new(
            PathBuf::from("management.sock"),
            context,
            crate::windows::Launch::default(),
            tx,
        );
        app.tab = WorkspaceTab::Profiles;
        (app, rx)
    }

    fn seed_instances(app: &mut AppState) {
        let rows = vec![
            Row {
                instance: Instance {
                    name: "core-hk".into(),
                    kind: CoreKind::Core,
                    config: PathBuf::from("config/core-hk.toml"),
                },
                pid: Some(1234),
                state: "Running".into(),
                uptime: 185,
                changed: true,
            },
            Row {
                instance: Instance {
                    name: "relay-us".into(),
                    kind: CoreKind::Server,
                    config: PathBuf::from("config/relay-us.toml"),
                },
                pid: None,
                state: "Stopped".into(),
                uptime: 0,
                changed: false,
            },
        ];
        let mut d1 = InstanceDetails::default();
        d1.listeners = vec!["127.0.0.1:1080".into()];
        d1.outbound_count = 8;
        d1.rules = 24;
        d1.auto_start = true;
        d1.diagnostics_supported = true;
        d1.subscription_nodes_supported = true;
        let details = HashMap::from([
            ("core-hk".into(), d1),
            ("relay-us".into(), InstanceDetails::default()),
        ]);
        app.apply_backend_event(BackendEvent::InstancesUpdated { rows, details });
        app.node_sources = vec![NodeSourceInfo {
            path: PathBuf::from("config/core-hk.nodes.toml"),
            relative_or_name: "core-hk.nodes.toml".into(),
            kind: NodeSourceKind::Companion,
            exists: true,
            writable: true,
            outbound_count: 5,
        }];
        app.node_tags = vec!["hk-01".into(), "hk-02".into()];
        app.subscription_nodes = BTreeMap::from([(
            "airport-a".into(),
            SubscriptionNodes {
                url: "https://example.com/sub".into(),
                tags: vec!["hk-01".into(), "hk-02".into()],
            },
        )]);
    }

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_master_detail_and_narrow_80x24_cleanly() {
        let (mut app, _rx) = make_app();
        seed_instances(&mut app);

        for (w, h) in [(120, 34), (80, 24), (56, 18)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|f| shell::render(&app, f)).unwrap();
            let txt = buffer_text(&terminal);
            assert!(txt.contains("core-hk"), "missing core-hk at {w}x{h}");
            assert!(txt.contains("relay-us"), "missing relay-us at {w}x{h}");
        }

        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| shell::render(&app, f)).unwrap();
        let txt = buffer_text(&terminal);
        assert!(txt.contains("127.0.0.1:1080"));
        assert!(txt.contains("core-hk.nodes.toml"));
        assert!(txt.contains("airport-a"));
    }

    #[test]
    fn instance_selection_updates_active_and_loads_docs() {
        let (mut app, mut rx) = make_app();
        seed_instances(&mut app);
        while rx.try_recv().is_ok() {}

        assert_eq!(app.active_instance_name(), Some("core-hk"));
        let outcome = handle_key(&mut app, KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(outcome, KeyOutcome::Handled);
        assert_eq!(app.active_instance_name(), Some("relay-us"));

        let mut cmds = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            cmds.push(cmd);
        }
        assert!(cmds
            .iter()
            .any(|c| matches!(c, UiCommand::SelectInstance(n) if n == "relay-us")));
        assert!(cmds
            .iter()
            .any(|c| matches!(c, UiCommand::LoadCoreDoc { instance } if instance == "relay-us")));
        assert!(app.node_sources.is_empty());

        let outcome = handle_key(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(outcome, KeyOutcome::Handled);
        assert_eq!(app.active_instance_name(), Some("core-hk"));
        let mut back_cmds = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            back_cmds.push(cmd);
        }
        assert!(back_cmds
            .iter()
            .any(|c| matches!(c, UiCommand::LoadNodeSources { instance } if instance == "core-hk")));
        assert!(back_cmds
            .iter()
            .any(|c| matches!(c, UiCommand::LoadSubscriptionNodes { instance } if instance == "core-hk")));
    }

    #[test]
    fn start_stop_reload_restart_validate_and_split_commands() {
        let (mut app, mut rx) = make_app();
        seed_instances(&mut app);
        while rx.try_recv().is_ok() {}

        // core-hk is running -> Enter / x stops it
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            KeyOutcome::Handled
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::StopInstance { ref instance }) if instance == "core-hk"
        ));

        // relay-us is stopped -> x starts it
        handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        while rx.try_recv().is_ok() {}
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            KeyOutcome::Handled
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::StartInstance { ref instance }) if instance == "relay-us"
        ));

        // Switch back to core-hk and test r / R / v / S / X
        handle_key(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        while rx.try_recv().is_ok() {}

        handle_key(&mut app, KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::ReloadInstance { ref instance }) if instance == "core-hk"
        ));

        handle_key(&mut app, KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::RestartInstance { ref instance }) if instance == "core-hk"
        ));

        handle_key(&mut app, KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::ValidateInstance { ref instance }) if instance == "core-hk"
        ));

        handle_key(&mut app, KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::UpdateSubscriptions { ref instance }) if instance == "core-hk"
        ));

        handle_key(&mut app, KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::SplitInlineNodes { ref instance }) if instance == "core-hk"
        ));
    }

    #[test]
    fn remove_profile_opens_danger_confirm_and_executes_on_confirm() {
        let (mut app, mut rx) = make_app();
        seed_instances(&mut app);
        while rx.try_recv().is_ok() {}

        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Char('D'), KeyModifiers::SHIFT)),
            KeyOutcome::Handled
        );
        assert!(matches!(
            app.modal,
            Some(ModalState::Confirm { danger: true, .. })
        ));

        // Confirm via shell modal routing
        assert_eq!(
            shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)),
            KeyOutcome::Handled
        );
        assert!(app.modal.is_none());
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::RemoveInstance { ref instance }) if instance == "core-hk"
        ));
    }

    #[test]
    fn create_import_clone_inline_add_and_editors_work() {
        let (mut app, mut rx) = make_app();
        seed_instances(&mut app);
        while rx.try_recv().is_ok() {}

        // n -> Create Core prompt
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        assert!(matches!(
            app.modal,
            Some(ModalState::InputPrompt {
                on_submit: PromptTarget::CreateInstance { kind: CoreKind::Core },
                ..
            })
        ));
        app.modal = None;

        // N -> Create Server prompt
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT));
        assert!(matches!(
            app.modal,
            Some(ModalState::InputPrompt {
                on_submit: PromptTarget::CreateInstance { kind: CoreKind::Server },
                ..
            })
        ));
        app.modal = None;

        // i -> ImportConfig prompt
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        assert!(matches!(
            app.modal,
            Some(ModalState::InputPrompt {
                on_submit: PromptTarget::ImportConfig { ref instance },
                ..
            }) if instance == "core-hk"
        ));
        app.modal = None;

        // I -> ImportNodes prompt
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('I'), KeyModifiers::SHIFT));
        assert!(matches!(
            app.modal,
            Some(ModalState::InputPrompt {
                on_submit: PromptTarget::ImportNodes { ref instance, .. },
                ..
            }) if instance == "core-hk"
        ));
        app.modal = None;

        // c -> CloneConfig prompt
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(matches!(
            app.modal,
            Some(ModalState::InputPrompt {
                on_submit: PromptTarget::CloneConfig { ref instance },
                ..
            }) if instance == "core-hk"
        ));
        app.modal = None;

        // a -> inline Add Existing Config flow (captures_text_input blocks global keys!)
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        assert!(captures_text_input(&app));
        for ch in "D:/configs/edge.toml".chars() {
            shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            app.profiles.inline_add.as_ref().map(|i| i.step),
            Some(AddStep::Name)
        );
        // Tab switches to Server
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!captures_text_input(&app));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::AddInstance {
                ref name,
                kind: CoreKind::Server,
                ref config,
            }) if name == "edge" && config == &PathBuf::from("D:/configs/edge.toml")
        ));

        // e -> built-in editor; E -> external editor
        app.loaded_doc = Some(LoadedDoc {
            instance: "core-hk".into(),
            kind: DocKind::Core,
            path: PathBuf::from("config/core-hk.toml"),
            text: "log_level = \"info\"\n".into(),
            original: "log_level = \"info\"\n".into(),
            revision: "1".into(),
            writable: true,
        });
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE)),
            KeyOutcome::Handled
        );
        assert!(matches!(app.modal, Some(ModalState::TextEditor(_))));
        app.modal = None;

        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Char('E'), KeyModifiers::SHIFT)),
            KeyOutcome::OpenExternalEditor {
                path: PathBuf::from("config/core-hk.toml"),
                instance: "core-hk".into(),
                kind: DocKind::Core,
                draft_text: Some("log_level = \"info\"\n".into()),
                original: Some("log_level = \"info\"\n".into()),
            }
        );
    }

    #[test]
    fn mouse_click_selects_second_instance() {
        let (mut app, mut rx) = make_app();
        seed_instances(&mut app);
        while rx.try_recv().is_ok() {}

        let area = Rect::new(0, 0, 100, 26);
        // left_rect starts at (0,0), border top at y=0, row 0 is y=1, row 1 (relay-us) is y=2
        let handled = handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 5,
                row: 2,
                modifiers: KeyModifiers::NONE,
            },
            area,
        );
        assert!(handled);
        assert_eq!(app.active_instance_name(), Some("relay-us"));
    }
}
