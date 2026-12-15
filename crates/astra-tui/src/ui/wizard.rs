//! First-run 3-step onboarding wizard modal:
//! Step 1: ImportSource + PreviewImport
//! Step 2: InboundTakeover checkboxes
//! Step 3: Summary + ImportSource -> Connect
use super::layers::Handled;
use super::*;
use crate::client::wizard::{WizardImportMethod, WizardStep};
use crate::kit::tokens::{self, Role};

impl Ui {
    pub(super) fn key_wizard_layer(&mut self, key: event::KeyEvent) -> Handled {
        if !self.wizard.open {
            return Handled::Pass;
        }
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        if key.code == KeyCode::Esc {
            self.wizard.skip();
            return Handled::Consumed(Input::Idle);
        }
        match self.wizard.step {
            WizardStep::ImportSource => {
                if ctrl && key.code == KeyCode::Char('u') {
                    self.wizard.source_input.clear();
                    self.wizard.preview = None;
                    self.wizard.preview_error = None;
                    return Handled::Consumed(Input::Idle);
                }
                match key.code {
                    KeyCode::Up => {
                        self.wizard.method = match self.wizard.method {
                            WizardImportMethod::SubscriptionUrl => WizardImportMethod::SkipManual,
                            WizardImportMethod::LocalFile => WizardImportMethod::SubscriptionUrl,
                            WizardImportMethod::SkipManual => WizardImportMethod::LocalFile,
                        };
                        self.wizard.preview = None;
                        self.wizard.preview_error = None;
                        return Handled::Consumed(Input::Idle);
                    }
                    KeyCode::Down => {
                        self.wizard.method = match self.wizard.method {
                            WizardImportMethod::SubscriptionUrl => WizardImportMethod::LocalFile,
                            WizardImportMethod::LocalFile => WizardImportMethod::SkipManual,
                            WizardImportMethod::SkipManual => WizardImportMethod::SubscriptionUrl,
                        };
                        self.wizard.preview = None;
                        self.wizard.preview_error = None;
                        return Handled::Consumed(Input::Idle);
                    }
                    KeyCode::Tab => {
                        if self.wizard.method != WizardImportMethod::SkipManual {
                            return Handled::Consumed(self.client.wizard_preview_import());
                        }
                        return Handled::Consumed(Input::Idle);
                    }
                    KeyCode::Backspace
                        if self.wizard.method != WizardImportMethod::SkipManual =>
                    {
                        self.wizard.source_input.pop();
                        self.wizard.preview = None;
                        self.wizard.preview_error = None;
                        return Handled::Consumed(Input::Idle);
                    }
                    KeyCode::Char(c)
                        if self.wizard.method != WizardImportMethod::SkipManual
                            && !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        self.wizard.source_input.push(c);
                        self.wizard.preview = None;
                        self.wizard.preview_error = None;
                        return Handled::Consumed(Input::Idle);
                    }
                    KeyCode::Enter => {
                        if self.wizard.method == WizardImportMethod::SkipManual {
                            self.wizard.skip();
                            return Handled::Consumed(Input::Idle);
                        }
                        if self.wizard.preview.is_none() && !self.wizard.preview_loading {
                            if self.wizard.source_input.trim().is_empty() {
                                self.wizard.preview_error =
                                    Some(t("Enter a subscription URL or local config file path").into());
                                return Handled::Consumed(Input::Idle);
                            }
                            return Handled::Consumed(self.client.wizard_preview_import());
                        }
                        self.wizard.next_step();
                        return Handled::Consumed(Input::Idle);
                    }
                    _ => {}
                }
            }
            WizardStep::InboundTakeover => match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    self.wizard_takeover_cursor = self.wizard_takeover_cursor.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.wizard_takeover_cursor = (self.wizard_takeover_cursor + 1).min(2);
                }
                KeyCode::Char(' ') => match self.wizard_takeover_cursor {
                    0 => self.wizard.takeover.system_proxy = !self.wizard.takeover.system_proxy,
                    1 => self.wizard.takeover.tun = !self.wizard.takeover.tun,
                    _ => self.wizard.takeover.allow_lan = !self.wizard.takeover.allow_lan,
                },
                KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => {
                    self.wizard.prev_step();
                }
                KeyCode::Enter => {
                    self.wizard.next_step();
                }
                _ => {}
            },
            WizardStep::Complete => match key.code {
                KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => {
                    self.wizard.prev_step();
                }
                KeyCode::Enter => {
                    return Handled::Consumed(self.client.wizard_complete());
                }
                _ => {}
            },
        }
        Handled::Consumed(Input::Idle)
    }

    pub(super) fn render_wizard(&self, f: &mut Frame<'_>) {
        if !self.wizard.open {
            return;
        }
        let step_num = match self.wizard.step {
            WizardStep::ImportSource => 1,
            WizardStep::InboundTakeover => 2,
            WizardStep::Complete => 3,
        };
        let title = format!(" {} · {} {step_num} / 3 ", t("Astra Setup"), t("Step"));
        let area = f.area();
        let popup = crate::kit::layout::popup(
            area,
            72,
            16,
            crate::kit::layout::Anchor::Center,
        );
        crate::kit::layout::clear_popup(f, popup);
        let footer = t(match self.wizard.step {
            WizardStep::ImportSource => "Tab preview · Enter continue · Esc skip",
            WizardStep::InboundTakeover => "Space toggle · Enter next · Backspace back · Esc skip",
            WizardStep::Complete => "Enter import & connect · Backspace back · Esc skip",
        });
        let block = crate::kit::Panel::new(title)
            .focused(true)
            .hints(Line::from(crate::theme::key_hints_fit(
                &format!(" {footer} "),
                popup.width.saturating_sub(4) as usize,
                "?",
            )))
            .block();
        let inner = block.inner(popup);
        f.render_widget(block, popup);
        if inner.width < 10 || inner.height < 5 {
            return;
        }

        let active_step = tokens::fg(Role::Accent).add_modifier(Modifier::BOLD);
        let step_bar = Line::from(vec![
            Span::styled(
                if step_num == 1 {
                    format!(" [1 {}] ", t("Import nodes"))
                } else {
                    format!("  1 {}  ", t("Import nodes"))
                },
                if step_num == 1 {
                    active_step
                } else {
                    tokens::fg(Role::TextMuted)
                },
            ),
            Span::styled(" ── ", tokens::fg(Role::TextFaint)),
            Span::styled(
                if step_num == 2 {
                    format!(" [2 {}] ", t("Inbound takeover"))
                } else {
                    format!("  2 {}  ", t("Inbound takeover"))
                },
                if step_num == 2 {
                    active_step
                } else {
                    tokens::fg(Role::TextMuted)
                },
            ),
            Span::styled(" ── ", tokens::fg(Role::TextFaint)),
            Span::styled(
                if step_num == 3 {
                    format!(" [3 {}] ", t("Finish"))
                } else {
                    format!("  3 {}  ", t("Finish"))
                },
                if step_num == 3 {
                    active_step
                } else {
                    tokens::fg(Role::TextMuted)
                },
            ),
        ]);

        let g = tokens::glyphs();
        let mut lines = vec![
            step_bar,
            Line::styled(
                g.hbar.repeat(inner.width as usize),
                tokens::fg(Role::Line),
            ),
        ];
        let radio = |on: bool| {
            Span::styled(
                if on { "  (●) " } else { "  ( ) " },
                tokens::fg(if on { Role::Accent } else { Role::TextMuted }),
            )
        };
        match self.wizard.step {
            WizardStep::ImportSource => {
                lines.push(Line::raw(format!(" {}", t("Choose how to import nodes:"))));
                let url_on = self.wizard.method == WizardImportMethod::SubscriptionUrl;
                let file_on = self.wizard.method == WizardImportMethod::LocalFile;
                let skip_on = self.wizard.method == WizardImportMethod::SkipManual;
                lines.push(Line::from(vec![
                    radio(url_on),
                    Span::raw(t("Import from subscription URL")),
                ]));
                if url_on {
                    lines.push(Line::from(vec![
                        Span::raw("      [ "),
                        Span::styled(
                            if self.wizard.source_input.is_empty() {
                                "https://sub.example.org/token_xxxx▏".to_owned()
                            } else {
                                format!("{}▏", self.wizard.source_input)
                            },
                            tokens::fg(Role::Accent),
                        ),
                        Span::raw(" ]"),
                    ]));
                }
                lines.push(Line::from(vec![
                    radio(file_on),
                    Span::raw(t("Import from local file")),
                ]));
                if file_on {
                    lines.push(Line::from(vec![
                        Span::raw("      [ "),
                        Span::styled(
                            if self.wizard.source_input.is_empty() {
                                "/path/to/nodes.toml▏".to_owned()
                            } else {
                                format!("{}▏", self.wizard.source_input)
                            },
                            tokens::fg(Role::Accent),
                        ),
                        Span::raw(" ]"),
                    ]));
                }
                lines.push(Line::from(vec![
                    radio(skip_on),
                    Span::raw(t("Skip for now, configure manually later")),
                ]));
                lines.push(Line::raw(""));
                if self.wizard.preview_loading {
                    lines.push(Line::styled(
                        format!("  {}   {} {}", t("Preview"), self.spinner(), t("Parsing nodes…")),
                        tokens::fg(Role::Warning),
                    ));
                } else if let Some(preview) = &self.wizard.preview {
                    let regions = preview
                        .regions
                        .iter()
                        .map(|(r, c)| format!("{r} {c}"))
                        .collect::<Vec<_>>()
                        .join(" · ");
                    let region_suffix = if regions.is_empty() {
                        String::new()
                    } else {
                        format!(" ({regions})")
                    };
                    lines.push(Line::from(vec![
                        Span::styled(format!("  {}   ", t("Preview")), tokens::fg(Role::TextMuted)),
                        Span::styled(
                            format!(
                                "{} {} {}{region_suffix}",
                                g.ok,
                                preview.valid_count,
                                t("valid nodes")
                            ),
                            tokens::fg(Role::Success),
                        ),
                    ]));
                    if preview.invalid_count > 0 {
                        lines.push(Line::styled(
                            format!(
                                "             {} {} {}",
                                g.warn,
                                preview.invalid_count,
                                t("invalid nodes will be skipped")
                            ),
                            tokens::fg(Role::Warning),
                        ));
                    }
                } else if let Some(err) = &self.wizard.preview_error {
                    lines.push(Line::styled(
                        format!("  {}   {} {err}", t("Preview"), g.fail),
                        tokens::fg(Role::Danger),
                    ));
                }
            }
            WizardStep::InboundTakeover => {
                lines.push(Line::raw(format!(
                    " {}",
                    t("Select inbound modes enabled after connecting:")
                )));
                lines.push(Line::raw(""));
                let items = [
                    (t("System proxy"), self.wizard.takeover.system_proxy),
                    (t("TUN mode"), self.wizard.takeover.tun),
                    (t("Allow LAN"), self.wizard.takeover.allow_lan),
                ];
                for (idx, (label, checked)) in items.iter().enumerate() {
                    let selected = idx == self.wizard_takeover_cursor;
                    let prefix = if selected { g.chevron_r } else { " " };
                    let mark = if *checked { "[x]" } else { "[ ]" };
                    lines.push(Line::styled(
                        format!("  {prefix} {mark} {label}"),
                        if selected {
                            crate::theme::selected()
                        } else {
                            Style::default()
                        },
                    ));
                }
            }
            WizardStep::Complete => {
                lines.push(Line::raw(format!(" {}", t("Confirm initial configuration:"))));
                lines.push(Line::raw(""));
                lines.push(Line::from(vec![
                    Span::styled(format!("  {}: ", t("Profile")), tokens::fg(Role::TextMuted)),
                    Span::raw(self.wizard.target_profile.clone()),
                ]));
                let node_summary = self
                    .wizard
                    .preview
                    .as_ref()
                    .map(|p| format!("{} {}", p.valid_count, t("valid nodes")))
                    .unwrap_or_else(|| t("Pending").to_owned());
                lines.push(Line::from(vec![
                    Span::styled(format!("  {}: ", t("Nodes")), tokens::fg(Role::TextMuted)),
                    Span::raw(format!("{node_summary} ({})", self.wizard.source_input.trim())),
                ]));
                let mut takeovers = Vec::new();
                if self.wizard.takeover.system_proxy {
                    takeovers.push(t("System proxy"));
                }
                if self.wizard.takeover.tun {
                    takeovers.push(t("TUN"));
                }
                if self.wizard.takeover.allow_lan {
                    takeovers.push(t("Allow LAN"));
                }
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  {}: ", t("Inbound takeover")),
                        tokens::fg(Role::TextMuted),
                    ),
                    Span::raw(if takeovers.is_empty() {
                        t("Local listeners only").to_owned()
                    } else {
                        takeovers.join(" + ")
                    }),
                ]));
                if self.wizard.submitting {
                    lines.push(Line::styled(
                        format!("  {} {}", self.spinner(), t("Writing nodes and connecting…")),
                        tokens::fg(Role::Warning),
                    ));
                }
            }
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    }
}
