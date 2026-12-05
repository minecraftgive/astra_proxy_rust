use crate::client::navigation::*;
use crate::client::{editor::Editor, tr};
use crate::client::{i18n::t, protocol::*, state::*};
use anyhow::{Context, Result};

impl Client {
    pub fn operations_for(&self, row: &Row) -> Vec<Operation> {
        let mut ops = row_operations(row);
        if row.instance.kind == Kind::Core
            && self.active_core().map(|r| &r.instance.name) != Some(&row.instance.name)
        {
            ops.insert(1.min(ops.len()), Operation::Activate);
        }
        ops
    }
    pub fn operations(&self) -> Vec<Operation> {
        self.selected()
            .map(|row| self.operations_for(row))
            .unwrap_or_default()
    }
    pub fn switch_core(&mut self, kind: Kind) {
        self.kind = kind;
    }
    pub fn operation(&mut self, operation: Operation) -> Input {
        let Some(row) = self.selected().cloned() else {
            return Input::Idle;
        };
        self.operate_on(&row, operation)
    }
    pub fn operate_on(&mut self, row: &Row, operation: Operation) -> Input {
        let name = row.instance.name.clone();
        let running = row.pid.is_some();
        let action = match operation {
            Operation::Start => {
                if running {
                    self.message = "Already running".into();
                    None
                } else {
                    Some(Action::Start(name))
                }
            }
            Operation::Stop => {
                if running {
                    Some(Action::Stop(name))
                } else {
                    self.message = "Already stopped".into();
                    None
                }
            }
            Operation::ForceStart => {
                if !running && row.instance.kind != Kind::Server {
                    self.prompt(Prompt::ForceStart(name));
                }
                None
            }
            Operation::Restart => Some(if running {
                Action::Restart(name)
            } else {
                Action::Start(name)
            }),
            Operation::UpdateSubscriptions => Some(Action::UpdateSubscriptions(name)),
            Operation::Reload => {
                if running {
                    Some(Action::Reload(name))
                } else {
                    self.message = "Not running".into();
                    None
                }
            }
            Operation::Activate => {
                if row.instance.kind == Kind::Core {
                    let input = self.activate_profile(name.clone());
                    self.message = tr!("Active profile switched to {}", name);
                    return input;
                }
                None
            }
            Operation::Edit => {
                self.suspend_editor();
                // A cached editor's original is a baseline, not the current source file.
                // Re-read through the manager so external changes and conflict metadata survive.
                self.overlays.ready_editors.remove(&name);
                Some(Action::Read(name))
            }
            Operation::Logs => return self.open_logs(name),
            Operation::Diagnostics | Operation::NetTools => {
                if row.instance.kind != Kind::Core {
                    return Input::Idle;
                }
                if !self
                    .details
                    .get(&name)
                    .is_some_and(|d| d.diagnostics_supported)
                {
                    self.message = "Restart manager to enable diagnostics".into();
                    None
                } else {
                    self.overlays.open_nettools = matches!(operation, Operation::NetTools);
                    Some(Action::Diagnostics(name))
                }
            }
            Operation::Explain => {
                if row.instance.kind != Kind::Core || !running {
                    return Input::Idle;
                }
                if !self
                    .details
                    .get(&name)
                    .is_some_and(|d| d.explanation_supported)
                {
                    self.message = "Restart manager to enable route explanation".into();
                } else {
                    self.prompt(Prompt::Explain(name));
                }
                None
            }
            Operation::Config => {
                self.prompt(Prompt::Config(name));
                None
            }
            Operation::Copy => {
                self.prompt(Prompt::Clone(name));
                None
            }
            Operation::ExportConfig => {
                let text = std::fs::read_to_string(&row.instance.config).with_context(|| {
                    format!("Read configuration {}", row.instance.config.display())
                });
                match text.and_then(|text| crate::client::export::export_config(&text)) {
                    Ok(text) => self.prompt(Prompt::ExportConfig { text }),
                    Err(error) => self.notify_error(format!("{error:#}")),
                }
                None
            }
            Operation::ExportTerminal => {
                return self.copy_terminal_commands();
            }
            Operation::Remove => {
                if running {
                    self.message = "Stop instance before removing".into();
                } else {
                    self.prompt(Prompt::Remove(name));
                }
                None
            }
        };
        action
            .map(|action| Input::Run(action, None))
            .unwrap_or(Input::Idle)
    }
    pub fn cores_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| r.instance.kind == Kind::Core)
            .count()
    }
    pub fn close_viewer(&mut self) {
        if let Some(mut viewer) = self.viewer.take() {
            // Reopening a log starts on the current session again.
            viewer.settings.session = None;
            self.log_settings
                .insert(viewer.name.clone(), viewer.settings.clone());
        }
        self.active_log = None;
    }
    pub fn open_logs(&mut self, name: String) -> Input {
        self.page = LOGS;
        if self.viewer.as_ref().is_some_and(|v| v.name == name) {
            return Input::Idle;
        }
        self.close_viewer();
        Input::Run(Action::Logs(name), None)
    }
    pub fn toggle_active(&mut self) -> Input {
        let Some(row) = self.active_core() else {
            self.message = t("No profile yet · 8 then n to create one").into();
            return Input::Idle;
        };
        let name = row.instance.name.clone();
        Input::Run(
            if row.pid.is_some() {
                Action::Stop(name)
            } else {
                Action::Start(name)
            },
            None,
        )
    }
    pub fn active_operation(&mut self, operation: Operation) -> Input {
        if self.kind == Kind::Server {
            return self.operation(operation);
        }
        let Some(row) = self.active_core().cloned() else {
            self.message = t("No profile yet · 8 then n to create one").into();
            return Input::Idle;
        };
        self.kind = Kind::Core;
        self.operate_on(&row, operation)
    }
    pub fn core_operation(&mut self, operation: Operation) -> Input {
        let Some(row) = self.active_core().cloned() else {
            self.message = t("No profile yet · 8 then n to create one").into();
            return Input::Idle;
        };
        let previous_kind = self.kind;
        self.kind = Kind::Core;
        let input = self.operate_on(&row, operation);
        if !matches!(operation, Operation::Edit) {
            self.kind = previous_kind;
        }
        input
    }
    pub fn explain_active_route(&mut self) -> Input {
        let Some(row) = self.active_core() else {
            self.message = t("No profile yet · 8 then n to create one").into();
            return Input::Idle;
        };
        if row.pid.is_none() {
            self.message = t("Not running").into();
            return Input::Idle;
        }
        if self
            .details
            .get(&row.instance.name)
            .is_some_and(|d| d.modes.iter().any(|m| m == "Standalone"))
        {
            self.message = t("Standalone mode has no routing rules").into();
            return Input::Idle;
        }
        self.core_operation(Operation::Explain)
    }
    pub fn edit_nodes(&mut self) -> Input {
        if self.active_core().is_none() {
            self.message = t("No profile yet · 8 then n to create one").into();
            return Input::Idle;
        }
        self.suspend_editor();
        self.kind = Kind::Core;
        self.navigate(NODES)
    }
    pub fn node_search(&mut self) -> Input {
        if self.active_core().is_none() {
            self.message = t("No profile yet · 8 then n to create one").into();
            return Input::Idle;
        }
        self.suspend_editor();
        self.kind = Kind::Core;
        if self.page == NODES && self.editor.is_none() {
            if let Some(editor) = self.node_editor.as_mut() {
                editor.begin_search();
                return Input::Idle;
            }
        }
        self.overlays.search_on_open = true;
        let input = self.navigate(NODES);
        self.apply_pending_search();
        input
    }
    pub fn edit_rules(&mut self) -> Input {
        if self.active_core().is_none() {
            self.message = t("No profile yet · 8 then n to create one").into();
            return Input::Idle;
        }
        self.suspend_editor();
        self.kind = Kind::Core;
        self.navigate(RULES)
    }
    pub fn rule_search(&mut self) -> Input {
        if self.active_core().is_none() {
            self.message = t("No profile yet · 8 then n to create one").into();
            return Input::Idle;
        }
        self.suspend_editor();
        self.kind = Kind::Core;
        if self.page == RULES && self.editor.is_none() {
            if let Some(editor) = self.rule_editor.as_mut() {
                editor.begin_search();
                return Input::Idle;
            }
        }
        self.overlays.search_on_open = true;
        let input = self.navigate(RULES);
        self.apply_pending_search();
        input
    }
    pub fn find(&mut self, page: usize, query: &str) -> bool {
        self.find_direction(page, query, false)
    }
    pub fn find_direction(&mut self, page: usize, query: &str, backwards: bool) -> bool {
        let query = query.to_lowercase();
        let hit = |text: &str| text.to_lowercase().contains(&query);
        if page == PROXIES {
            let Some(snapshot) = self.live() else {
                return false;
            };
            // Candidates in display order: each group, then its members.
            let mut found = vec![];
            for (g, group) in snapshot.groups.iter().enumerate() {
                if hit(&group.name) {
                    found.push((g, None, group.name.clone()));
                }
                for (m, member) in group.members.iter().enumerate() {
                    if hit(&member.name) {
                        found.push((g, Some(m), group.name.clone()));
                    }
                }
            }
            let order = |g: usize, m: Option<usize>| (g, m.map_or(0, |m| m + 1));
            let current = order(
                self.live_state.group_selection,
                self.runtime_picker.as_ref().map(|(_, cursor)| *cursor),
            );
            let candidate = if backwards {
                found
                    .iter()
                    .rev()
                    .find(|(g, m, _)| order(*g, *m) < current)
                    .or(found.last())
            } else {
                found
                    .iter()
                    .find(|(g, m, _)| order(*g, *m) > current)
                    .or(found.first())
            };
            let Some((g, m, name)) = candidate.cloned() else {
                return false;
            };
            self.live_state.group_selection = g;
            self.runtime_picker = m.map(|m| (name, m));
            return true;
        }
        let text = |row: &Row| {
            let mut text = format!("{} {}", row.instance.name, row.instance.config.display());
            if let Some(d) = self.details.get(&row.instance.name) {
                text.push(' ');
                text.push_str(&d.listeners.join(" "));
                text.push(' ');
                text.push_str(&d.outbounds.join(" "));
            }
            text
        };
        let count = self.rows.len();
        if count == 0 {
            return false;
        }
        let selected = self.selected_profile.min(count - 1);
        let order: Vec<usize> = if backwards {
            (0..selected)
                .rev()
                .chain((selected..count).rev())
                .collect()
        } else {
            ((selected + 1)..count).chain(0..=selected).collect()
        };
        let Some(index) = order.into_iter().find(|&i| hit(&text(&self.rows[i]))) else {
            return false;
        };
        self.selected_profile = index;
        self.kind = self.rows[index].instance.kind;
        true
    }
    pub fn log_source(&self) -> Option<String> {
        if self.kind == Kind::Server {
            return self.selected().map(|row| row.instance.name.clone());
        }
        self.active_core().map(|row| row.instance.name.clone())
    }
}

impl Client {
    pub fn activate_profile(&mut self, name: String) -> Input {
        self.runtime.pending_proxy_selection = None;
        self.suspend_editor();
        self.active_profile = Some(name);
        self.runtime_picker = None;
        if self.page == crate::client::navigation::LOGS {
            self.close_viewer();
        }
        if self.page == NODES {
            self.ensure_node_editor()
        } else {
            self.ensure_rule_editor()
        }
    }
}

impl Client {
    pub fn copy_terminal_commands(&mut self) -> Input {
        self.copy_terminal_commands_with(crate::client::clipboard::copy)
    }
    pub fn copy_terminal_commands_with(&mut self, copy: impl FnOnce(&str) -> Result<()>) -> Input {
        let result = self
            .terminal_export_profile()
            .context(t("No profile yet"))
            .and_then(|row| {
                std::fs::read_to_string(&row.instance.config).with_context(|| {
                    format!("Read configuration {}", row.instance.config.display())
                })
            })
            .and_then(|text| crate::client::export::current_shell_commands(&text))
            .and_then(|text| copy(&text));
        self.overlays.operation_failed = result.is_err();
        self.message = match result {
            Ok(()) => t("Terminal proxy commands copied to clipboard").into(),
            Err(error) => tr!(
                "Cannot copy terminal proxy commands: {}",
                format!("{error:#}")
            ),
        };
        self.tasks
            .notice_result(&self.message, self.overlays.operation_failed);
        Input::Idle
    }
}

impl Client {
    pub fn test_selected_group(&mut self) -> Input {
        let Some(name) = self
            .live()
            .and_then(|s| s.groups.get(self.live_state.group_selection))
            .map(|g| g.name.clone())
        else {
            return Input::Idle;
        };
        self.runtime_action(astra_model::runtime::Command::TestGroup(name))
    }
    pub fn close_all_connections(&mut self) -> Input {
        if !self.connection_rows().is_empty() {
            if let Some(row) = self.active_core() {
                self.prompt(Prompt::CloseAll {
                    name: row.instance.name.clone(),
                    pid: row.pid,
                });
            }
        }
        Input::Idle
    }
    pub fn server_action(&mut self, action: ServerAction) -> Input {
        if !matches!(action, ServerAction::Quit)
            && !self
                .selected()
                .is_some_and(|row| row.instance.kind == Kind::Server)
        {
            return Input::Idle;
        }
        match action {
            ServerAction::Quit => self.run_command(crate::client::commands::Id::Quit),
            ServerAction::Toggle => {
                self.operation(if self.selected().is_some_and(|r| r.pid.is_some()) {
                    Operation::Stop
                } else {
                    Operation::Start
                })
            }
            ServerAction::Reload => self.operation(Operation::Reload),
            ServerAction::Edit => self.operation(Operation::Edit),
            ServerAction::Logs => self.operation(Operation::Logs),
            ServerAction::Validate => self.selected().map_or(Input::Idle, |row| {
                Input::Run(Action::Validate(row.instance.name.clone()), None)
            }),
        }
    }
}
#[derive(Clone, Copy)]
pub enum ServerAction {
    Quit,
    Toggle,
    Reload,
    Edit,
    Logs,
    Validate,
}

impl Client {
    /// Execute a command in the visible page, ignoring retained editors in other windows.
    pub fn run_page_command(&mut self, page: usize, id: crate::client::commands::Id) -> Input {
        use crate::client::commands::Id;
        self.page = page;
        match id {
            Id::Search => {
                if page == crate::client::navigation::LOGS {
                    if let Some(viewer) = &mut self.viewer {
                        viewer.begin_search();
                    }
                } else if matches!(page, OVERVIEW | CONNECTIONS) {
                    self.page = CONNECTIONS;
                    self.live_state.connection_filtering = true;
                } else if page == NODES {
                    return self.node_search();
                } else if page == RULES {
                    return self.rule_search();
                } else {
                    self.prompt(Prompt::Find(page));
                }
                Input::Idle
            }
            Id::NextMatch | Id::PreviousMatch => {
                let backwards = id == Id::PreviousMatch;
                if let Some(editor) = self.active_editor_mut().filter(|e| e.browsing()) {
                    let _ = editor.find_again(backwards);
                } else if page == crate::client::navigation::LOGS {
                    if let Some(viewer) = &mut self.viewer {
                        if viewer.browsing() {
                            viewer.find_again(backwards);
                        }
                    }
                } else if page == CONNECTIONS && !self.live_state.connection_filter.is_empty() {
                    let count = self.connection_rows().len();
                    if count > 0 {
                        let current = self.live_state.connection_selection.min(count - 1);
                        self.select_connection(if backwards {
                            (current + count - 1) % count
                        } else {
                            (current + 1) % count
                        });
                    }
                } else {
                    let query = self.searches.get(&page).cloned().unwrap_or_default();
                    if !query.is_empty() {
                        self.find_direction(page, &query, backwards);
                    }
                }
                Input::Idle
            }
            Id::Pause => {
                if page == crate::client::navigation::LOGS {
                    if let Some(viewer) = &mut self.viewer {
                        viewer.toggle_pause();
                    }
                    Input::Idle
                } else {
                    self.toggle_live_pause()
                }
            }
            _ => self.run_command(id),
        }
    }
    pub fn search_current(&mut self) -> Input {
        if let Some(editor) = self.active_editor_mut() {
            editor.begin_search();
        } else if let Some(viewer) = &mut self.viewer {
            viewer.begin_search();
        } else if matches!(self.page, OVERVIEW | CONNECTIONS) {
            self.page = CONNECTIONS;
            self.live_state.connection_filtering = true;
        } else if self.page == crate::client::navigation::DNS {
            self.dns_state.filtering = true;
            self.dns_state.query_open = false;
            self.dns_state.status_open = false;
            self.dns_state.detail = false;
        } else if self.page == NODES {
            return self.node_search();
        } else if self.page == RULES {
            return self.rule_search();
        } else {
            self.prompt(Prompt::Find(self.page));
        }
        Input::Idle
    }
    pub fn find_next(&mut self, backwards: bool) -> Input {
        if let Some(editor) = self.active_editor_mut() {
            if editor.browsing() {
                let _ = editor.find_again(backwards);
            }
        } else if let Some(viewer) = &mut self.viewer {
            if viewer.browsing() {
                viewer.find_again(backwards);
            }
        } else if self.page == CONNECTIONS && !self.live_state.connection_filter.is_empty() {
            let count = self.connection_rows().len();
            if count > 0 {
                let current = self.live_state.connection_selection.min(count - 1);
                self.select_connection(if backwards {
                    (current + count - 1) % count
                } else {
                    (current + 1) % count
                });
            }
        } else {
            let query = self.searches.get(&self.page).cloned().unwrap_or_default();
            if !query.is_empty() {
                self.find_direction(self.page, &query, backwards);
            }
        }
        Input::Idle
    }
    pub fn monitor_target_row(&self) -> Option<&Row> {
        if self.page == PROFILES || self.kind == Kind::Server {
            self.selected()
        } else {
            self.active_core().or_else(|| self.selected())
        }
    }
    pub fn monitor_target(&self) -> Option<String> {
        self.monitor_target_row()
            .map(|row| row.instance.name.clone())
    }
    pub fn open_monitor(&mut self) {
        if let Some(row) = self.monitor_target_row().cloned() {
            let control_socket = self
                .details
                .get(&row.instance.name)
                .and_then(|d| d.control_socket.clone());
            let mut monitor = crate::client::monitor::View::new(row.instance.name).with_target(
                row.instance.kind,
                row.pid,
                control_socket,
            );
            monitor.notify = self.notify.clone();
            self.overlays.monitor = Some(monitor);
        } else {
            self.message = t("Select an instance to monitor").into();
        }
    }
}

#[cfg(test)]
#[path = "test/terminal_export_test.rs"]
mod terminal_export_tests;

#[derive(Clone, Copy)]
pub enum ProfileAction {
    Create,
    Toggle,
    Inspect,
    Validate,
    Operation(Operation),
}
#[derive(Clone, Copy)]
pub enum EditorAction {
    UpdateSubscriptions,
    MigrateSubscriptions,
    Import,
    ImportItems { rules: bool },
    ExportItems { share: bool },
    SplitInlineNodes,
    AttachNodeFile,
    AddSubscriptionNodeFile,
    DetachNodeFile,
    PrevNodeSource,
    NextNodeSource,
    Save,
    Search,
    Suspend,
}
impl Client {
    pub fn paste_content(&mut self, text: &str) {
        if self.prompt.is_some() {
            self.paste_prompt(text);
        } else if self.active_editor().is_some_and(Editor::browsing) {
            if let Err(error) = self.submit(Prompt::Import, text.to_owned()) {
                self.notify_error(format!("{error:#}"));
            }
        } else if let Some(editor) = self.active_editor_mut() {
            editor.paste(text);
        } else if let Some(viewer) = &mut self.viewer {
            viewer.paste(text);
        }
    }
    pub fn profile_action(&mut self, action: ProfileAction) -> Input {
        match action {
            ProfileAction::Create => {
                self.prompt(Prompt::AddName(self.kind));
                Input::Idle
            }
            ProfileAction::Toggle => {
                self.operation(if self.selected().is_some_and(|r| r.pid.is_some()) {
                    Operation::Stop
                } else {
                    Operation::Start
                })
            }
            ProfileAction::Inspect => self.operation(Operation::Diagnostics),
            ProfileAction::Validate => self.selected().map_or(Input::Idle, |row| {
                Input::Run(Action::Validate(row.instance.name.clone()), None)
            }),
            ProfileAction::Operation(operation) => self.operation(operation),
        }
    }
    pub fn editor_action(&mut self, action: EditorAction) -> Input {
        let kind = self.kind;
        match action {
            EditorAction::PrevNodeSource => return self.cycle_node_source(-1),
            EditorAction::NextNodeSource => return self.cycle_node_source(1),
            EditorAction::AttachNodeFile => {
                if self.active_core().is_none() {
                    self.message = t("No profile yet · 8 then n to create one").into();
                } else {
                    self.prompt(Prompt::AttachNodeFile);
                }
                return Input::Idle;
            }
            EditorAction::AddSubscriptionNodeFile => {
                if self.active_core().is_none() {
                    self.message = t("No profile yet · 8 then n to create one").into();
                } else {
                    self.prompt(Prompt::AddSubscription);
                }
                return Input::Idle;
            }
            EditorAction::DetachNodeFile => {
                let Some(core) = self.active_core() else {
                    self.message = t("No profile yet · 8 then n to create one").into();
                    return Input::Idle;
                };
                let name = core.instance.name.clone();
                if let Some(source) = self.active_node_source_info() {
                    if source.kind == NodeSourceKind::External {
                        self.prompt(Prompt::DetachNodeFile {
                            name,
                            path: source.path.clone(),
                            label: source.relative_or_name.clone(),
                        });
                    } else {
                        self.message = t("Companion node file cannot be detached").into();
                    }
                } else {
                    self.message = t("Select an external node file first").into();
                }
                return Input::Idle;
            }
            _ => {}
        }
        let Some(editor) = self.active_editor_mut() else {
            return Input::Idle;
        };
        let scope = editor.scope;
        match action {
            EditorAction::UpdateSubscriptions => {
                if matches!(
                    scope,
                    crate::client::editor::EditorScope::Config
                        | crate::client::editor::EditorScope::Nodes
                ) && editor.is_dirty()
                {
                    self.message = t("Save subscription changes (Ctrl-S) before updating").into();
                } else {
                    return Input::Run(Action::UpdateSubscriptions(editor.name.clone()), None);
                }
            }
            EditorAction::MigrateSubscriptions if editor.browsing() => {
                let name = editor.name.clone();
                let original = editor.original.clone();
                match editor.prepare_save() {
                    Ok(text) => {
                        let target_path = self
                            .rows
                            .iter()
                            .find(|r| r.instance.name == name)
                            .map(|r| r.instance.config.clone())
                            .unwrap_or_default();
                        let core_stem = target_path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(name.as_str());
                        let mut reserved = std::collections::HashSet::new();
                        reserved.insert(format!("{core_stem}.nodes.toml"));
                        match astra_convert::subscription::migrate_subscriptions_to_node_files(
                            core_stem,
                            &text,
                            &reserved,
                            None,
                        ) {
                            Ok(Some(_)) => {
                                return Input::Run(
                                    Action::MigrateSubscriptions {
                                        name,
                                        original,
                                        text,
                                    },
                                    None,
                                );
                            }
                            Ok(None) => self.message = t("No subscriptions to migrate").into(),
                            Err(error) => self.notify_error(format!("{error:#}")),
                        }
                    }
                    Err(error) => self.notify_error(format!("{error:#}")),
                }
            }
            EditorAction::Import => {
                if editor.browsing() {
                    self.prompt(Prompt::Import);
                } else {
                    self.message = "Confirm or cancel the field before importing".into();
                }
            }
            EditorAction::ImportItems { rules } if editor.browsing() => match scope {
                crate::client::editor::EditorScope::Routing => {
                    self.prompt(Prompt::ImportRule(crate::client::import::MergeMode::Append));
                }
                crate::client::editor::EditorScope::Nodes => {
                    if rules {
                        self.message = t("Routing rules moved to the Rules page (6)").into();
                    } else {
                        self.prompt(Prompt::ImportNode(crate::client::import::MergeMode::Append));
                    }
                }
                crate::client::editor::EditorScope::Config => {
                    self.message = t(if rules {
                        "Routing rules moved to the Rules page (6)"
                    } else {
                        "Manage nodes on the Nodes page (5)"
                    })
                    .into();
                }
            },
            EditorAction::ExportItems { share } if editor.browsing() => match scope {
                crate::client::editor::EditorScope::Routing => {
                    if share {
                        self.message =
                            t("Share links export nodes from the Nodes page (5)").into();
                    } else if editor.selected_rule_index().is_ok() {
                        match editor.export_selected_rule() {
                            Ok(text) => self.prompt(Prompt::ExportRule { text }),
                            Err(error) => self.notify_error(format!("{error:#}")),
                        }
                    } else {
                        self.message = t("Select a rule to export").into();
                    }
                }
                crate::client::editor::EditorScope::Nodes if kind == Kind::Core => {
                    return self.start_node_export(share);
                }
                crate::client::editor::EditorScope::Config => {
                    self.message = t("Manage nodes on the Nodes page (5)").into();
                }
                _ => {}
            },
            EditorAction::SplitInlineNodes if editor.browsing() => {
                let name = editor.name.clone();
                let original = editor.original.clone();
                match editor.prepare_save() {
                    Ok(text) => match Editor::split_inline_nodes_texts(&text, None) {
                        Ok(_) => {
                            return Input::Run(
                                Action::SplitInlineNodes {
                                    name,
                                    original,
                                    text,
                                },
                                None,
                            );
                        }
                        Err(error) => self.notify_error(format!("{error:#}")),
                    },
                    Err(error) => self.notify_error(format!("{error:#}")),
                }
            }
            EditorAction::Save => return self.run_command(crate::client::commands::Id::Save),
            EditorAction::Search => editor.begin_search(),
            EditorAction::Suspend if scope == crate::client::editor::EditorScope::Config => {
                self.suspend_editor()
            }
            _ => {}
        }
        Input::Idle
    }
    pub fn log_command(&mut self, command: crate::client::logs::Command) -> Input {
        let Some(viewer) = &self.viewer else {
            return Input::Idle;
        };
        let name = viewer.name.clone();
        match command {
            crate::client::logs::Command::Close => self.close_viewer(),
            crate::client::logs::Command::Reconnect => return Input::Run(Action::Logs(name), None),
            crate::client::logs::Command::Capture(level) => {
                return Input::Run(Action::SetLogLevel { name, level }, None)
            }
            crate::client::logs::Command::Session(session) => {
                let mut settings = viewer.settings.clone();
                settings.session = session;
                self.log_settings.insert(name.clone(), settings);
                return Input::Run(Action::Logs(name), None);
            }
            crate::client::logs::Command::None => {}
        }
        Input::Idle
    }
}

impl Client {
    pub fn select_instance(&mut self, kind: Kind, name: &str) -> bool {
        let Some(index) = self
            .rows
            .iter()
            .position(|row| row.instance.kind == kind && row.instance.name == name)
        else {
            return false;
        };
        self.kind = kind;
        self.selected_profile = index;
        true
    }
}

pub fn row_operations(row: &Row) -> Vec<Operation> {
    let mut operations = if row.pid.is_some() {
        vec![Operation::Stop, Operation::Restart, Operation::Reload]
    } else {
        vec![Operation::Start]
    };
    if row.pid.is_none() && row.instance.kind != Kind::Server {
        operations.push(Operation::ForceStart);
    }
    operations.extend([Operation::Edit, Operation::Logs, Operation::ExportConfig]);
    if row.instance.kind != Kind::Server {
        operations.extend([
            Operation::Config,
            Operation::Copy,
            Operation::ExportTerminal,
        ]);
    }
    if row.instance.kind == Kind::Core {
        operations.push(Operation::Diagnostics);
        operations.push(Operation::NetTools);
        operations.push(Operation::UpdateSubscriptions);
        if row.pid.is_some() {
            operations.push(Operation::Explain);
        }
    }
    if row.pid.is_none() {
        operations.push(Operation::Remove);
    }
    operations
}

#[cfg(test)]
mod command_tests {
    use super::*;
    #[test]
    fn document_undo_does_not_replace_an_open_search_input() {
        let mut client = Client::new(Kind::Core);
        let mut editor = Editor::new("proxy".into(), "socks5_listen='127.0.0.1:1080'\n".into());
        editor
            .import("socks5_listen='127.0.0.1:1081'\n".into())
            .unwrap();
        editor.begin_search();
        client.editor = Some(editor);
        client.run_command(crate::client::commands::Id::Undo);
        assert_eq!(
            client.editor.as_ref().unwrap().text(),
            "socks5_listen='127.0.0.1:1081'\n"
        );
        assert!(!client.editor.as_ref().unwrap().browsing());
        client.editor.as_mut().unwrap().cancel_input();
        client.run_command(crate::client::commands::Id::Undo);
        assert_eq!(
            client.editor.as_ref().unwrap().text(),
            "socks5_listen='127.0.0.1:1080'\n"
        );
    }
}
