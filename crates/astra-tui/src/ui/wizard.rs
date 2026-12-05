//! First-run 3-step onboarding wizard modal:
//! Step 1: ImportSource + PreviewImport
//! Step 2: InboundTakeover checkboxes
//! Step 3: Summary + ImportSource -> Connect
use super::layers::Handled;
use super::*;
use crate::client::wizard::{WizardImportMethod, WizardStep};
use crate::kit::theme::Tone;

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
                                    Some("请输入订阅 URL 或本地配置文件路径".into());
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
        let title = format!(" Astra 初始化引导 · 步骤 {step_num} / 3 ");
        let area = f.area();
        let popup = crate::kit::layout::popup(
            area,
            72,
            16,
            crate::kit::layout::Anchor::Center,
        );
        crate::kit::layout::clear_popup(f, popup);
        let footer = match self.wizard.step {
            WizardStep::ImportSource => "[Tab] 预览节点 · [Enter] 确认导入并继续 · [Esc] 跳过引导",
            WizardStep::InboundTakeover => "[Space] 切换 · [Enter] 下一步 · [Backspace] 上一步 · [Esc] 跳过引导",
            WizardStep::Complete => "[Enter] 确认导入并连接 · [Backspace] 上一步 · [Esc] 跳过引导",
        };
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

        let step_bar = Line::from(vec![
            Span::styled(
                if step_num == 1 {
                    " [1 导入节点] "
                } else {
                    "  1 导入节点  "
                },
                if step_num == 1 {
                    Style::default()
                        .fg(crate::kit::theme::FOCUS)
                        .add_modifier(ratatui::style::Modifier::BOLD)
                } else {
                    crate::kit::theme::label()
                },
            ),
            Span::styled(" ── ", crate::kit::theme::separator()),
            Span::styled(
                if step_num == 2 {
                    " [2 配置入站接管] "
                } else {
                    "  2 配置入站接管  "
                },
                if step_num == 2 {
                    Style::default()
                        .fg(crate::kit::theme::FOCUS)
                        .add_modifier(ratatui::style::Modifier::BOLD)
                } else {
                    crate::kit::theme::label()
                },
            ),
            Span::styled(" ── ", crate::kit::theme::separator()),
            Span::styled(
                if step_num == 3 {
                    " [3 完成初始化] "
                } else {
                    "  3 完成初始化  "
                },
                if step_num == 3 {
                    Style::default()
                        .fg(crate::kit::theme::FOCUS)
                        .add_modifier(ratatui::style::Modifier::BOLD)
                } else {
                    crate::kit::theme::label()
                },
            ),
        ]);

        let mut lines = vec![step_bar, Line::styled("─".repeat(inner.width as usize), crate::kit::theme::separator())];
        match self.wizard.step {
            WizardStep::ImportSource => {
                lines.push(Line::raw(" 请选择节点导入方式："));
                let url_on = self.wizard.method == WizardImportMethod::SubscriptionUrl;
                let file_on = self.wizard.method == WizardImportMethod::LocalFile;
                let skip_on = self.wizard.method == WizardImportMethod::SkipManual;
                lines.push(Line::from(vec![
                    Span::styled(
                        if url_on { "  (●) " } else { "  ( ) " },
                        Style::default().fg(if url_on { Color::Cyan } else { dashboard::MUTED }),
                    ),
                    Span::raw("通过订阅链接 (URL) 导入"),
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
                            Style::default().fg(Color::Cyan),
                        ),
                        Span::raw(" ]"),
                    ]));
                }
                lines.push(Line::from(vec![
                    Span::styled(
                        if file_on { "  (●) " } else { "  ( ) " },
                        Style::default().fg(if file_on { Color::Cyan } else { dashboard::MUTED }),
                    ),
                    Span::raw("从本地配置文件导入"),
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
                            Style::default().fg(Color::Cyan),
                        ),
                        Span::raw(" ]"),
                    ]));
                }
                lines.push(Line::from(vec![
                    Span::styled(
                        if skip_on { "  (●) " } else { "  ( ) " },
                        Style::default().fg(if skip_on { Color::Cyan } else { dashboard::MUTED }),
                    ),
                    Span::raw("暂不导入，稍后手动配置"),
                ]));
                lines.push(Line::raw(""));
                if self.wizard.preview_loading {
                    lines.push(Line::styled(
                        format!("  导入预检   {} 正在解析节点…", self.spinner()),
                        Style::default().fg(Tone::Warning.color()),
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
                        Span::styled("  导入预检   ", crate::kit::theme::label()),
                        Span::styled(
                            format!("✓ 解析出 {} 个有效节点{region_suffix}", preview.valid_count),
                            Style::default().fg(Tone::Success.color()),
                        ),
                    ]));
                    if preview.invalid_count > 0 {
                        lines.push(Line::styled(
                            format!(
                                "             ⚠ {} 个节点格式无效，导入时将自动忽略",
                                preview.invalid_count
                            ),
                            Style::default().fg(Tone::Warning.color()),
                        ));
                    }
                } else if let Some(err) = &self.wizard.preview_error {
                    lines.push(Line::styled(
                        format!("  导入预检   ✕ {err}"),
                        Style::default().fg(Tone::Danger.color()),
                    ));
                }
            }
            WizardStep::InboundTakeover => {
                lines.push(Line::raw(" 请选择连接后自动接管的入站模式："));
                lines.push(Line::raw(""));
                let items = [
                    ("系统代理 (System Proxy)", self.wizard.takeover.system_proxy),
                    ("TUN 模式 (虚拟网卡接管)", self.wizard.takeover.tun),
                    ("允许局域网连接 (Allow LAN)", self.wizard.takeover.allow_lan),
                ];
                for (idx, (label, checked)) in items.iter().enumerate() {
                    let selected = idx == self.wizard_takeover_cursor;
                    let prefix = if selected { "▸" } else { " " };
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
                lines.push(Line::raw(" 确认初始化配置："));
                lines.push(Line::raw(""));
                lines.push(Line::from(vec![
                    Span::styled("  目标配置档: ", crate::kit::theme::label()),
                    Span::raw(self.wizard.target_profile.clone()),
                ]));
                let node_summary = self
                    .wizard
                    .preview
                    .as_ref()
                    .map(|p| format!("{} 个有效节点", p.valid_count))
                    .unwrap_or_else(|| "待导入".into());
                lines.push(Line::from(vec![
                    Span::styled("  导入节点  : ", crate::kit::theme::label()),
                    Span::raw(format!("{node_summary} ({})", self.wizard.source_input.trim())),
                ]));
                let mut takeovers = Vec::new();
                if self.wizard.takeover.system_proxy {
                    takeovers.push("系统代理");
                }
                if self.wizard.takeover.tun {
                    takeovers.push("TUN");
                }
                if self.wizard.takeover.allow_lan {
                    takeovers.push("允许局域网");
                }
                lines.push(Line::from(vec![
                    Span::styled("  入站接管  : ", crate::kit::theme::label()),
                    Span::raw(if takeovers.is_empty() {
                        "仅本地监听".to_owned()
                    } else {
                        takeovers.join(" + ")
                    }),
                ]));
                if self.wizard.submitting {
                    lines.push(Line::styled(
                        format!("  {} 正在写入节点并启动连接…", self.spinner()),
                        Style::default().fg(Tone::Warning.color()),
                    ));
                }
            }
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    }
}
