use crate::client::{i18n::t, node_transfer, protocol::*, state::*, tr};
use anyhow::{Context, Result};
use std::path::PathBuf;

impl Client {
    pub fn submit(&mut self, prompt: Prompt, input: String) -> Result<Option<Action>> {
        let cwd = self.working_dir.clone();
        Ok(match prompt {
            Prompt::AddName => {
                anyhow::ensure!(
                    !input.is_empty()
                        && input.len() <= 24
                        && input
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'),
                    t("Name: 1–24 letters, digits, - or _")
                );
                Some(Action::Create { name: input })
            }
            Prompt::Config(name) => Some(Action::SetConfig(name, absolute(&input, &cwd)?)),
            Prompt::Clone(name) => Some(Action::CloneConfig(name, absolute(&input, &cwd)?)),
            Prompt::ExportConfig { text }
            | Prompt::ExportRule { text }
            | Prompt::ExportTerminal { text, .. } => {
                let path = absolute(&input, &cwd)?;
                crate::client::export::write_new(&path, &text)?;
                self.message = tr!("Exported to {}", path.display());
                None
            }
            Prompt::ExportNode { text, share } => {
                let path = node_transfer::export_path(&input, &cwd, share)?;
                crate::client::export::write_new(&path, &text)?;
                self.message = tr!("Exported to {}", path.display());
                None
            }
            Prompt::ExportNodeDestination { .. } | Prompt::ImportNodeSelection { .. } => None,
            Prompt::Remove(name) if input == "yes" => Some(Action::Remove(name)),
            Prompt::ForceStart(name) if input == "yes" => Some(Action::ForceStart(name)),
            Prompt::ForceTakeover { instance, .. } if input == "yes" => {
                Some(Action::ActivateProfile {
                    name: instance,
                    force: true,
                })
            }
            Prompt::Remedy(remedy) if input == "yes" => match self.apply_remedy(remedy) {
                Input::Run(action, _) => Some(action),
                _ => None,
            },
            Prompt::Shutdown if input == "yes" => Some(Action::Shutdown),
            Prompt::Discard if input == "yes" => self.discard_current_draft(),
            Prompt::OverwriteConflict { scope, path } if input == "yes" => {
                match self.prepare_overwrite_save(scope, path) {
                    Ok(action) => Some(action),
                    Err(error) => {
                        self.notify_error(format!("{error:#}"));
                        None
                    }
                }
            }
            Prompt::OverwriteConflict { scope, path } if input == "reload" => {
                let target = match scope {
                    crate::client::editor::EditorScope::Routing => self
                        .active_core()
                        .map(|r| Action::ReadRouting(r.instance.name.clone())),
                    crate::client::editor::EditorScope::Nodes => self.active_core().map(|r| {
                        Action::ReadNodes {
                            name: r.instance.name.clone(),
                            path: path.clone().or_else(|| self.active_node_source.clone()),
                        }
                    }),
                    crate::client::editor::EditorScope::Config => {
                        self.editor.as_ref().map(|e| Action::Read(e.name.clone()))
                    }
                };
                self.discard_current_draft().or(target)
            }
            Prompt::AttachNodeFile => {
                anyhow::ensure!(
                    !input.is_empty(),
                    "{}",
                    t("Enter a node file path (e.g. nodes/hk.nodes.toml)")
                );
                let name = self
                    .active_core()
                    .map(|r| r.instance.name.clone())
                    .context(t("Open a configuration first"))?;
                Some(Action::AttachNodeFile { name, entry: input })
            }
            Prompt::AddSubscription => {
                let (sub_name, url) = parse_add_subscription_input(&input)?;
                let name = self
                    .active_core()
                    .map(|r| r.instance.name.clone())
                    .context(t("Open a configuration first"))?;
                Some(Action::AddSubscriptionNodeFile {
                    name,
                    sub_name,
                    url,
                })
            }
            Prompt::DetachNodeFile { name, path, .. } if input == "yes" => {
                Some(Action::DetachNodeFile { name, path })
            }
            Prompt::QuitUnsaved => None,
            Prompt::Find(page) => {
                if !input.is_empty() {
                    self.overlays.last_find = input.clone();
                    self.searches.insert(page, input.clone());
                    if !self.find(page, &input) {
                        self.message = tr!("No match for \"{}\"", input);
                    }
                }
                None
            }
            Prompt::CloseAll { name, pid } if input == "yes" => Some(Action::Runtime {
                name,
                command: astra_model::runtime::Command::Disconnect(None),
                expected_pid: pid,
            }),
            Prompt::ElevateTun { name, pid } if input == "yes" => Some(Action::PrepareElevation {
                name,
                expected_pid: pid,
            }),
            Prompt::StopActive { name, .. } if input == "yes" => Some(Action::Disconnect(name)),
            Prompt::DirectCoreSocket => {
                let path = absolute(&input, &cwd)?;
                self.direct_core = Some(path.clone());
                if !crate::client::layout::PageId::from_sub_page(self.page).allowed_in_direct_core()
                {
                    self.page = crate::client::navigation::OVERVIEW;
                }
                self.message = tr!("Connected to core socket: {}", path.display());
                None
            }
            Prompt::Explain(name) => Some(Action::ExplainRoute {
                name,
                request: crate::client::explanation::request(&input)?,
            }),
            Prompt::ImportNode(mode) => {
                self.prepare_node_import(&input, mode)?;
                None
            }
            Prompt::ImportRule(_) => {
                let editor = self.active_editor().context("Missing editor")?;
                anyhow::ensure!(
                    editor.scope == crate::client::editor::EditorScope::Routing,
                    "{}",
                    t("Routing rules moved to the Rules page (6)")
                );
                let resolved = crate::client::import::path(&input, &cwd)
                    .ok()
                    .filter(|p| p.is_file());
                let source = resolved
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| input.clone());
                let imported =
                    crate::client::import::rules_into_routing(&source, &cwd, &editor.text())?;
                self.active_editor_mut()
                    .context("Missing editor")?
                    .import(imported.text)?;
                self.message = "Imported rules to draft · Ctrl-S save".into();
                None
            }
            Prompt::Import => {
                use crate::client::editor::EditorScope;
                let share = astra_convert::share::is_share(&input);
                let editor = self.active_editor().context("Missing editor")?;
                let scope = editor.scope;
                if share {
                    if scope != EditorScope::Nodes {
                        anyhow::bail!("{}", t("Manage nodes on the Nodes page (5)"));
                    }
                    self.prepare_node_import(&input, crate::client::import::MergeMode::Append)?;
                    return Ok(None);
                }
                let current = editor.text();
                let original = editor.original.clone();
                let other_tags = editor.other_node_tags.clone();
                let (label, text, nodes_toml, routing_toml, warnings) = match scope {
                    EditorScope::Routing => {
                        let resolved = crate::client::import::path(&input, &cwd)
                            .ok()
                            .filter(|p| p.is_file());
                        let source = resolved
                            .as_ref()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_else(|| input.clone());
                        let current_default = toml::from_str::<toml::Value>(&current)
                            .ok()
                            .and_then(|v| v.get("default_action")?.as_str().map(str::to_owned));
                        let imported = crate::client::import::routing_file_at(
                            &source,
                            &cwd,
                            current_default.as_deref(),
                        )?;
                        let label = resolved
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| t("Routing input").into());
                        (label, imported.text, None, None, imported.warnings)
                    }
                    EditorScope::Nodes => {
                        let resolved = crate::client::import::path(&input, &cwd)
                            .ok()
                            .filter(|p| p.is_file());
                        let source = resolved
                            .as_ref()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_else(|| input.clone());
                        let imported = crate::client::import::nodes_file_at(&source, &cwd)?;
                        let _ = &other_tags;
                        let label = resolved
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| t("Nodes input").into());
                        (label, imported.text, None, None, imported.warnings)
                    }
                    EditorScope::Config => {
                        let path = crate::client::import::path(&input, &cwd)?;
                        let imported = crate::client::import::import_config(&path, &current)?;
                        (
                            path.display().to_string(),
                            imported.core_toml,
                            imported.nodes_toml,
                            imported.routing_toml,
                            imported.warnings,
                        )
                    }
                };
                if current != original
                    || !warnings.is_empty()
                    || nodes_toml.is_some()
                    || routing_toml.is_some()
                {
                    let mut notices = vec![label];
                    if nodes_toml.is_some() || routing_toml.is_some() {
                        let mut targets = vec!["core.toml"];
                        if nodes_toml.is_some() {
                            targets.push(".nodes.toml");
                        }
                        if routing_toml.is_some() {
                            targets.push(".routing.toml");
                        }
                        notices.push(format!(
                            "{}: {}",
                            t("Writes companion files atomically"),
                            targets.join(" + ")
                        ));
                    }
                    if current != original {
                        notices.push(t("Unsaved draft will be replaced").into());
                    }
                    notices.extend(warnings.iter().map(|s| t(s).to_owned()));
                    self.prompt(Prompt::ImportConfirm {
                        text,
                        nodes_toml,
                        routing_toml,
                        notices: notices.join("\n\n"),
                    });
                    self.overlays.scroll_reset_epoch =
                        self.overlays.scroll_reset_epoch.wrapping_add(1);
                } else {
                    self.active_editor_mut()
                        .context("Missing editor")?
                        .import(text)?;
                    self.sync_editor_tags();
                    self.message = "Imported to draft · Ctrl-S save".into();
                }
                None
            }
            Prompt::ImportConfirm {
                text,
                nodes_toml,
                routing_toml,
                ..
            } if input == "yes" => {
                if nodes_toml.is_some() || routing_toml.is_some() {
                    let core_original = self
                        .active_editor()
                        .filter(|e| e.scope == crate::client::editor::EditorScope::Config)
                        .map(|e| e.original.clone())
                        .unwrap_or_default();
                    let name = self
                        .active_editor()
                        .map(|e| e.name.clone())
                        .or_else(|| self.active_core().map(|r| r.instance.name.clone()))
                        .context("Missing editor")?;
                    return Ok(Some(Action::ImportBundle {
                        name,
                        core_original,
                        core_toml: text,
                        nodes_toml,
                        routing_toml,
                    }));
                }
                self.active_editor_mut()
                    .context("Missing editor")?
                    .import(text)?;
                self.sync_editor_tags();
                self.message = "Imported to draft · Ctrl-S save".into();
                None
            }
            _ => None,
        })
    }
}

fn sanitize_sub_name(raw: &str) -> String {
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
        "subscription".to_owned()
    } else {
        out
    }
}

fn parse_add_subscription_input(input: &str) -> Result<(String, String)> {
    let parts: Vec<&str> = input.split_whitespace().collect();
    let (raw_name, url_str) = match parts.as_slice() {
        [url] => (None, *url),
        [name, url] => (Some(*name), *url),
        _ => anyhow::bail!("{}", t("Enter a subscription URL or \"name URL\"")),
    };
    let parsed = astra_model::config::validate_remote_url(url_str)
        .map_err(|_| anyhow::anyhow!("{}", t("Invalid subscription URL (HTTP/HTTPS required)")))?;
    let sub_name = match raw_name {
        Some(name) => {
            let clean = sanitize_sub_name(name);
            anyhow::ensure!(
                !name.trim().is_empty() && !clean.is_empty(),
                "{}",
                t("Enter a valid subscription name")
            );
            clean
        }
        None => sanitize_sub_name(parsed.host_str().unwrap_or("subscription")),
    };
    Ok((sub_name, url_str.to_owned()))
}

fn absolute(text: &str, directory: &std::path::Path) -> Result<PathBuf> {
    anyhow::ensure!(!text.is_empty(), t("Enter a configuration file path"));
    let path = PathBuf::from(text);
    Ok(if path.is_absolute() {
        path
    } else {
        directory.join(path)
    })
}

/// Validation failure retains the submitted prompt and text for inline correction.
pub struct PromptError {
    pub prompt: Prompt,
    pub input: String,
    pub error: anyhow::Error,
}
impl std::fmt::Debug for PromptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromptError")
            .field("prompt", &self.prompt.title())
            .field("input", &self.input)
            .field("error", &self.error)
            .finish()
    }
}
impl Client {
    pub fn submit_prompt(&mut self, input: String) -> std::result::Result<Input, Box<PromptError>> {
        if let Some(prompt) = self
            .prompt
            .as_ref()
            .filter(|prompt| prompt.picker())
            .cloned()
        {
            return self.submit_transfer().map_err(|error| {
                self.prompt_error = Some(format!("{error:#}"));
                Box::new(PromptError {
                    prompt,
                    input,
                    error,
                })
            });
        }
        let Some(prompt) = self.prompt.take() else {
            return Ok(Input::Idle);
        };
        let input = input.trim().to_owned();
        match self.submit(prompt.clone(), input.clone()) {
            Ok(Some(action)) => {
                self.prompt_error = None;
                Ok(Input::Run(action, Some(Box::new((prompt, input)))))
            }
            Ok(None) => {
                self.prompt_error = None;
                Ok(Input::Idle)
            }
            Err(error) => {
                self.prompt_error = Some(format!("{error:#}"));
                self.prompt = Some(prompt.clone());
                self.input = input.clone();
                self.input_cursor = self.input.chars().count();
                Err(Box::new(PromptError {
                    prompt,
                    input,
                    error,
                }))
            }
        }
    }
    pub fn cancel_prompt(&mut self) {
        self.prompt = None;
        self.prompt_error = None;
    }
}

#[cfg(test)]
#[path = "test/prompts_test.rs"]
mod tests;

impl Prompt {
    pub fn body(&self) -> Option<String> {
        match self {
            Self::ImportConfirm { notices, .. } => Some(notices.clone()),
            Self::ForceStart(name) => Some(format!("{}\n\n{}\n\n{}", name,
                t("Replace previous session records for this instance. An unreachable previous process may still be running."),
                t("Active or inaccessible control endpoints still prevent replacement."))),
            Self::ForceTakeover { instance, stale_pid } => Some(format!(
                "{instance} 上次未正常退出{}。\n若对应监听端口当前处于空闲状态，可清理残留状态并安全接管启动。",
                stale_pid.map(|pid| format!(" (PID {pid})")).unwrap_or_default()
            )),
            Self::Remove(name) => Some(format!(
                "配置档 \"{name}\" 将从管理列表中移除，磁盘上的原始配置文件不会被删除。"
            )),
            Self::Remedy(Remedy::ReallocatePort {
                listener,
                occupied_port,
                suggested_port,
                occupant_name,
                occupant_pid,
                ..
            }) => Some(format!(
                "本地监听端口 {occupied_port} ({listener}) 已被外部进程 \"{}\" (PID {}) 占用。\n按 Enter 改用空闲端口 {suggested_port} 并连接（绝不终止外部进程）。",
                occupant_name.as_deref().unwrap_or("unknown"),
                occupant_pid.map_or_else(|| "?".into(), |p| p.to_string())
            )),
            Self::Remedy(Remedy::ElevateTun { instance }) => Some(format!(
                "配置档 {instance} 启用了 TUN 模式，需要管理员权限授权启动。"
            )),
            Self::Remedy(Remedy::ForceTakeover { instance, stale_pid }) => Some(format!(
                "配置档 {instance} 存在残留会话{}，按 Enter 清理状态并接管启动。",
                stale_pid.map(|pid| format!(" (PID {pid})")).unwrap_or_default()
            )),
            Self::Remedy(Remedy::ClearDiagnosticLatch) => {
                Some("存在未确认的诊断清理锁，按 Enter 清理残留诊断锁。".into())
            }
            Self::OverwriteConflict { .. } => Some(
                t("File changed on disk. o overwrite with draft · l reload from disk · n/Esc cancel").into(),
            ),
            Self::QuitUnsaved => Some(
                t("Unsaved configuration drafts remain. y save & quit · n discard & quit · Esc cancel").into(),
            ),
            Self::DetachNodeFile { label, .. } => Some(format!(
                "{label}\n\n{}",
                t("Removes the path from node_files without deleting the file on disk.")
            )),
            _ => None,
        }
    }
}
