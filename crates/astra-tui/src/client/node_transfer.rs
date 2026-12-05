//! Configuration-node import and export intent, shared by every frontend.
pub use crate::app::editor::node_transfer::*;
use crate::client::{
    protocol::Kind,
    state::{Client, Input, Prompt},
};
use anyhow::{Context, Result};

impl Client {
    pub fn start_node_export(&mut self, share: bool) -> Input {
        let result = (|| {
            anyhow::ensure!(
                self.kind == Kind::Core,
                "Configuration does not match this core"
            );
            let editor = self.active_editor().context("Missing editor")?;
            anyhow::ensure!(
                editor.scope == crate::client::editor::EditorScope::Nodes,
                "{}",
                crate::client::i18n::t("Manage nodes on the Nodes page (5)")
            );
            anyhow::ensure!(
                editor.browsing(),
                "Confirm or cancel the field before exporting"
            );
            if share {
                editor.export_selected_node_share()
            } else {
                editor.export_selected_node()
            }
        })();
        match result {
            Ok(text) => self.prompt(Prompt::ExportNodeDestination {
                text,
                share,
                clipboard: false,
            }),
            Err(error) => self.notify_error(format!("{error:#}")),
        }
        Input::Idle
    }

    pub fn prepare_node_import(
        &mut self,
        input: &str,
        mode: crate::client::import::MergeMode,
    ) -> Result<()> {
        anyhow::ensure!(
            self.kind == Kind::Core,
            "Configuration does not match this core"
        );
        let editor = self.active_editor().context("Missing editor")?;
        anyhow::ensure!(
            editor.scope == crate::client::editor::EditorScope::Nodes,
            "{}",
            crate::client::i18n::t("Manage nodes on the Nodes page (5)")
        );
        let name = editor.name.clone();
        let path = editor
            .source_path
            .clone()
            .unwrap_or_else(|| self.default_nodes_path(&name));
        let candidates = crate::client::import::node_candidates_at(input, &self.working_dir)?;
        let selected = (0..candidates.tags.len()).collect();
        self.prompt(Prompt::ImportNodeSelection {
            name,
            path,
            candidates,
            selected,
            cursor: 0,
            mode,
        });
        Ok(())
    }

    pub fn append_node_import_paste(&mut self, text: &str) {
        if !matches!(self.prompt, Some(Prompt::ImportNodeSelection { .. })) {
            return;
        }
        let normalized = if text.contains('\r') {
            text.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            text.to_owned()
        };
        if normalized.trim().is_empty() {
            return;
        }
        let more = match crate::client::import::node_candidates_at(&normalized, &self.working_dir) {
            Ok(more) => more,
            Err(error) => {
                let message = format!("{error:#}");
                self.prompt_error = Some(message.clone());
                self.notify_error(message);
                return;
            }
        };
        let Some(Prompt::ImportNodeSelection {
            candidates,
            selected,
            cursor,
            ..
        }) = self.prompt.as_mut()
        else {
            return;
        };
        let old_len = candidates.tags.len();
        match candidates.append(more) {
            Ok(added) => {
                selected.extend(old_len..candidates.tags.len());
                *cursor = old_len.min(candidates.tags.len().saturating_sub(1));
                self.prompt_error = None;
                self.overlays.operation_failed = false;
                self.message = crate::client::tr!(
                    "Appended {} node(s) ({} selected)",
                    added,
                    selected.len()
                );
            }
            Err(error) => {
                let message = format!("{error:#}");
                self.prompt_error = Some(message.clone());
                self.notify_error(message);
            }
        }
    }

    pub fn copy_node_export_with(
        &mut self,
        text: &str,
        copy: impl FnOnce(&str) -> Result<()>,
    ) -> Result<()> {
        copy(text)?;
        self.message = "Selected nodes copied to clipboard".into();
        Ok(())
    }

    pub fn node_transfer(&mut self, action: TransferAction) -> Option<Input> {
        self.node_transfer_with(action, crate::client::clipboard::copy)
    }
    pub fn node_transfer_with(
        &mut self,
        action: TransferAction,
        copy: impl FnOnce(&str) -> Result<()>,
    ) -> Option<Input> {
        if action == TransferAction::Confirm {
            let prompt = self.prompt.as_ref()?.clone();
            if !prompt.picker() {
                return None;
            }
            if let Err(error) = self.submit_transfer_with(copy) {
                self.prompt_error = Some(format!("{error:#}"));
                self.notify_error(format!("{error:#}"));
            }
            return Some(Input::Idle);
        }
        match self.prompt.as_mut()? {
            Prompt::ExportNodeDestination { clipboard, .. } => match action {
                TransferAction::SetDestination(value) => *clipboard = value,
                TransferAction::SwitchDestination
                | TransferAction::Previous
                | TransferAction::Next => *clipboard = !*clipboard,
                TransferAction::Cancel => self.prompt = None,
                _ => {}
            },
            Prompt::ImportNodeSelection {
                candidates,
                selected,
                cursor,
                ..
            } => match action {
                TransferAction::Cancel => self.prompt = None,
                TransferAction::SetCursor(index) => {
                    *cursor = index.min(candidates.tags.len().saturating_sub(1))
                }
                TransferAction::Previous => *cursor = cursor.saturating_sub(1),
                TransferAction::Next => {
                    *cursor = cursor
                        .saturating_add(1)
                        .min(candidates.tags.len().saturating_sub(1))
                }
                TransferAction::First => *cursor = 0,
                TransferAction::Last => *cursor = candidates.tags.len().saturating_sub(1),
                TransferAction::PagePrevious => *cursor = cursor.saturating_sub(10),
                TransferAction::PageNext => {
                    *cursor = cursor
                        .saturating_add(10)
                        .min(candidates.tags.len().saturating_sub(1))
                }
                TransferAction::ToggleIndex(index) => {
                    if index < candidates.tags.len() {
                        *cursor = index;
                        if selected.contains(&index) {
                            selected.retain(|i| *i != index);
                        } else {
                            selected.push(index);
                        }
                    }
                }
                TransferAction::Toggle => {
                    if selected.contains(cursor) {
                        selected.retain(|i| i != cursor);
                    } else if *cursor < candidates.tags.len() {
                        selected.push(*cursor);
                    }
                }
                TransferAction::ToggleAll => {
                    if selected.len() == candidates.tags.len() {
                        selected.clear();
                    } else {
                        *selected = (0..candidates.tags.len()).collect();
                    }
                }
                _ => {}
            },
            _ => return None,
        }
        Some(Input::Idle)
    }

    /// Submit the current picker, retaining it unchanged when validation or copying fails.
    pub fn submit_transfer(&mut self) -> Result<Input> {
        self.submit_transfer_with(crate::client::clipboard::copy)
    }
    pub fn submit_transfer_with(&mut self, copy: impl FnOnce(&str) -> Result<()>) -> Result<Input> {
        let prompt = self
            .prompt
            .clone()
            .context("Missing node transfer prompt")?;
        match &prompt {
            Prompt::ExportNodeDestination {
                text,
                share,
                clipboard,
            } => {
                if *clipboard {
                    self.copy_node_export_with(text, copy)?;
                    self.prompt = None;
                } else {
                    self.prompt(Prompt::ExportNode {
                        text: text.clone(),
                        share: *share,
                    });
                }
            }
            Prompt::ImportNodeSelection { .. } => {
                self.apply_node_import(&prompt)?;
                self.prompt = None;
            }
            _ => anyhow::bail!("Missing node transfer prompt"),
        }
        Ok(Input::Idle)
    }

    pub fn apply_node_import(&mut self, prompt: &Prompt) -> Result<()> {
        let Prompt::ImportNodeSelection {
            name,
            path,
            candidates,
            selected,
            mode,
            ..
        } = prompt
        else {
            return Ok(());
        };
        let current_path = self
            .active_editor()
            .and_then(|editor| editor.source_path.clone())
            .unwrap_or_else(|| self.default_nodes_path(name));
        anyhow::ensure!(
            self.kind == Kind::Core && current_path == *path,
            "Import target changed; reopen node import"
        );
        let editor = self.active_editor_mut().context("Missing editor")?;
        anyhow::ensure!(
            editor.scope == crate::client::editor::EditorScope::Nodes && editor.name == *name,
            "Import target changed; reopen node import"
        );
        let imported = crate::client::import::merge_selected_nodes(
            &editor.text(),
            candidates,
            selected,
            *mode,
        )?;
        editor.import(imported.text)?;
        self.sync_editor_tags();
        self.message = "Imported nodes to draft · Ctrl-S save".into();
        Ok(())
    }
}

#[cfg(test)]
#[path = "test/node_transfer_test.rs"]
mod tests;

pub fn picker(prompt: &Prompt) -> Option<Picker> {
    use crate::client::i18n::t;
    Some(match prompt {
        Prompt::ExportNodeDestination {
            clipboard, share, ..
        } => Picker {
            items: vec![
                format!(
                    "{} · {}",
                    t("File or folder"),
                    if *share { "nodes.txt" } else { "nodes.toml" }
                ),
                t("Clipboard").to_owned(),
            ],
            cursor: usize::from(*clipboard),
            title: t("Export selected nodes").to_owned(),
            warnings: String::new(),
            kind: PickerKind::Export,
        },
        Prompt::ImportNodeSelection {
            candidates,
            selected,
            cursor,
            ..
        } => Picker {
            items: candidates
                .tags
                .iter()
                .enumerate()
                .map(|(index, tag)| {
                    format!(
                        "[{}] {}",
                        if selected.contains(&index) { "x" } else { " " },
                        tag.replace(['\r', '\n', '\t'], " ")
                    )
                })
                .collect(),
            cursor: *cursor,
            title: format!(
                "{} · {}/{}",
                t("Select nodes to import"),
                selected.len(),
                candidates.tags.len()
            ),
            warnings: candidates.warnings.join("\n"),
            kind: PickerKind::Import,
        },
        _ => return None,
    })
}
