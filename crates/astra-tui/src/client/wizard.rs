//! First-run 3-step onboarding wizard (`PreviewImport` -> `InboundTakeover` -> `Import + Connect`).
use astra_ipc::management::v2::{ImportPreview, ImportSource, InboundTakeover, InstanceDetails};
use crate::client::protocol::Row;
use std::{collections::HashMap, path::PathBuf};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WizardStep {
    #[default]
    ImportSource,
    InboundTakeover,
    Complete,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WizardImportMethod {
    #[default]
    SubscriptionUrl,
    LocalFile,
    SkipManual,
}

#[derive(Debug, Clone)]
pub struct WizardState {
    pub open: bool,
    pub skipped: bool,
    pub step: WizardStep,
    pub method: WizardImportMethod,
    pub source_input: String,
    pub preview: Option<ImportPreview>,
    pub preview_loading: bool,
    pub preview_error: Option<String>,
    pub takeover: InboundTakeover,
    pub target_profile: String,
    pub submitting: bool,
}

impl Default for WizardState {
    fn default() -> Self {
        Self {
            open: false,
            skipped: false,
            step: WizardStep::ImportSource,
            method: WizardImportMethod::SubscriptionUrl,
            source_input: String::new(),
            preview: None,
            preview_loading: false,
            preview_error: None,
            takeover: InboundTakeover {
                system_proxy: true,
                tun: false,
                allow_lan: false,
            },
            target_profile: "default".into(),
            submitting: false,
        }
    }
}

impl WizardState {
    pub fn open_for(&mut self, profile_name: Option<String>) {
        self.open = true;
        self.skipped = false;
        self.step = WizardStep::ImportSource;
        self.preview = None;
        self.preview_loading = false;
        self.preview_error = None;
        self.submitting = false;
        if let Some(name) = profile_name {
            self.target_profile = name;
        }
    }

    pub fn skip(&mut self) {
        self.open = false;
        self.skipped = true;
        self.submitting = false;
    }

    pub fn import_source(&self) -> Option<ImportSource> {
        let trimmed = self.source_input.trim();
        if trimmed.is_empty() {
            return None;
        }
        match self.method {
            WizardImportMethod::SubscriptionUrl => Some(ImportSource::SubscriptionUrl {
                url: trimmed.to_owned(),
            }),
            WizardImportMethod::LocalFile => Some(ImportSource::File {
                path: PathBuf::from(trimmed),
            }),
            WizardImportMethod::SkipManual => None,
        }
    }

    pub fn next_step(&mut self) {
        self.step = match self.step {
            WizardStep::ImportSource => WizardStep::InboundTakeover,
            WizardStep::InboundTakeover => WizardStep::Complete,
            WizardStep::Complete => WizardStep::Complete,
        };
    }

    pub fn prev_step(&mut self) {
        self.step = match self.step {
            WizardStep::ImportSource => WizardStep::ImportSource,
            WizardStep::InboundTakeover => WizardStep::ImportSource,
            WizardStep::Complete => WizardStep::InboundTakeover,
        };
    }
}

/// Trigger first-run wizard when no profile exists or the active profile has no nodes.
pub fn should_trigger_onboarding(
    rows: &[Row],
    details: &HashMap<String, InstanceDetails>,
    active_profile: Option<&str>,
) -> bool {
    if rows.is_empty() {
        return true;
    }
    let target = active_profile
        .and_then(|name| rows.iter().find(|r| r.instance.name == name))
        .or_else(|| rows.first());
    target.is_some_and(|row| {
        details
            .get(&row.instance.name)
            .is_some_and(|d| d.outbound_count == 0 && !d.config_unavailable)
    })
}

impl crate::client::state::Client {
    pub fn open_wizard(&mut self) {
        let name = self
            .active_core()
            .map(|r| r.instance.name.clone())
            .or_else(|| Some("default".into()));
        self.wizard.open_for(name);
    }

    pub fn wizard_preview_import(&mut self) -> crate::client::state::Input {
        let Some(source) = self.wizard.import_source() else {
            self.wizard.preview_error = Some("请输入订阅 URL 或本地配置文件路径".into());
            return crate::client::state::Input::Idle;
        };
        self.wizard.preview_loading = true;
        self.wizard.preview_error = None;
        crate::client::state::Input::Run(
            crate::client::protocol::Action::PreviewImport(source),
            None,
        )
    }

    pub fn wizard_complete(&mut self) -> crate::client::state::Input {
        let instance = if self.wizard.target_profile.trim().is_empty() {
            "default".to_owned()
        } else {
            self.wizard.target_profile.clone()
        };
        let takeover = self.wizard.takeover;
        match self.wizard.import_source() {
            Some(source) => {
                self.wizard.submitting = true;
                self.pending_post_save_action = Some(crate::client::protocol::Action::Connect {
                    name: instance.clone(),
                    takeover: Some(takeover),
                    force: false,
                });
                crate::client::state::Input::Run(
                    crate::client::protocol::Action::ImportSource {
                        name: instance,
                        source,
                        activate: true,
                    },
                    None,
                )
            }
            None => {
                self.wizard.open = false;
                self.wizard.skipped = true;
                crate::client::state::Input::Idle
            }
        }
    }
}

