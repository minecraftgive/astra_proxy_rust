use crate::client::{i18n::t, node_transfer, protocol::*, state::*, tr};
use anyhow::{Context, Result};
use std::path::PathBuf;

impl Client {
    pub fn submit(&mut self, prompt: Prompt, input: String) -> Result<Option<Action>> {
        let cwd = self.working_dir.clone();
        Ok(match prompt {
            Prompt::AddName(kind) => {
                anyhow::ensure!(
                    !input.is_empty()
                        && input.len() <= 24
                        && input
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'),
                    t("Name: 1–24 letters, digits, - or _")
                );
                Some(Action::Create { name: input, kind })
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
            Prompt::Shutdown if input == "yes" => Some(Action::Shutdown),
            Prompt::Discard if input == "yes" => self.discard_current_draft(),
            Prompt::OverwriteConflict { routing } if input == "yes" => {
                match self.prepare_overwrite_save(routing) {
                    Ok(action) => Some(action),
                    Err(error) => {
                        self.notify_error(format!("{error:#}"));
                        None
                    }
                }
            }
            Prompt::OverwriteConflict { routing } if input == "reload" => {
                let target = if routing {
                    self.active_core()
                        .map(|r| Action::ReadRouting(r.instance.name.clone()))
                } else {
                    self.editor.as_ref().map(|e| Action::Read(e.name.clone()))
                };
                self.discard_current_draft().or(target)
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
                    t("Routing rules moved to the Rules page (5)")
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
                let share = astra_convert::share::is_share(&input);
                let routing = self.editor.is_none() && self.editing_routing();
                if share {
                    if routing {
                        anyhow::bail!(
                            "{}",
                            t("Share links import nodes into a core profile, not routing rules")
                        );
                    }
                    self.prepare_node_import(&input, crate::client::import::MergeMode::Append)?;
                    return Ok(None);
                }
                let editor = self.active_editor().context("Missing editor")?;
                let current = editor.text();
                let original = editor.original.clone();
                let (label, imported) = if routing {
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
                    (label, imported)
                } else {
                    let path = crate::client::import::path(&input, &cwd)?;
                    let imported = crate::client::import::load(&path, self.kind, &current)?;
                    (path.display().to_string(), imported)
                };
                if current != original || !imported.warnings.is_empty() {
                    let mut notices = vec![label];
                    if current != original {
                        notices.push(t("Unsaved draft will be replaced").into());
                    }
                    notices.extend(imported.warnings.iter().map(|s| t(s).to_owned()));
                    self.prompt(Prompt::ImportConfirm {
                        text: imported.text,
                        notices: notices.join("\n\n"),
                    });
                    self.overlays.scroll_reset_epoch =
                        self.overlays.scroll_reset_epoch.wrapping_add(1);
                } else {
                    self.active_editor_mut()
                        .context("Missing editor")?
                        .import(imported.text)?;
                    self.message = "Imported to draft · Ctrl-S save".into();
                }
                None
            }
            Prompt::ImportConfirm { text, .. } if input == "yes" => {
                self.active_editor_mut()
                    .context("Missing editor")?
                    .import(text)?;
                self.message = "Imported to draft · Ctrl-S save".into();
                None
            }
            _ => None,
        })
    }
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
            Self::OverwriteConflict { .. } => Some(
                t("File changed on disk. y/o overwrite with draft · l reload from disk · n/Esc cancel").into(),
            ),
            Self::QuitUnsaved => Some(
                t("Unsaved configuration drafts remain. y save & quit · n discard & quit · Esc cancel").into(),
            ),
            _ => None,
        }
    }
}
