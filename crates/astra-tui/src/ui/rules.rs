//! View 4: `4:规则 (Rules)` — Structured / TOML / Diff subviews, atomic rule operations,
//! debounced `DryRunSave` impact summary, `ExplainRoute` simulator (with Fake-IP guard),
//! and `H` `ConfigHistory` rollback picker modal.
use super::dashboard::{BLUE, MUTED};
use super::layers::Handled;
use super::*;
use crate::client::navigation::PaneFocus;
use crate::client::rules::RulesSubview;
use crate::kit::theme::Tone;
use astra_model::config::routing::RoutingConfig;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::Modifier,
};

impl Ui {
    fn parsed_routing(&self) -> Option<RoutingConfig> {
        let editor = self.rule_editor.as_ref()?;
        toml::from_str::<RoutingConfig>(&editor.text()).ok()
    }

    pub(super) fn rule_text_hash(&self) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        let editor = self.rule_editor.as_ref()?;
        if !editor.is_dirty() {
            return None;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        editor.text().hash(&mut hasher);
        Some(hasher.finish())
    }

    pub(super) fn rules_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        if self.rule_sim_focus {
            let ctrl = key.modifiers == KeyModifiers::CONTROL;
            match key.code {
                KeyCode::Esc => {
                    self.rule_sim_focus = false;
                    return Some(Input::Idle);
                }
                KeyCode::Enter => {
                    return Some(self.client.submit_explain_simulator());
                }
                KeyCode::Backspace => {
                    self.rules.simulator.input.pop();
                    self.rules.simulator.error = None;
                    return Some(Input::Idle);
                }
                KeyCode::Char('u') if ctrl => {
                    self.rules.simulator.input.clear();
                    self.rules.simulator.error = None;
                    return Some(Input::Idle);
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.rules.simulator.input.push(c);
                    self.rules.simulator.error = None;
                    return Some(Input::Idle);
                }
                _ => return Some(Input::Idle),
            }
        }

        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        if ctrl && key.code == KeyCode::Char('e') {
            return Some(self.run_command(commands::Id::ExternalEditor));
        }
        if ctrl && key.code == KeyCode::Char('s') {
            return Some(self.run_command(commands::Id::Save));
        }
        if key.modifiers == KeyModifiers::ALT {
            let rules_len = self.parsed_routing().map_or(0, |r| r.rules.len());
            let idx = self.rules.selected_rule_index.unwrap_or(0);
            match key.code {
                KeyCode::Up if idx > 0 && idx < rules_len => {
                    self.rules.selected_rule_index = Some(idx - 1);
                    return Some(self.client.atomic_move_rule(idx, idx - 1));
                }
                KeyCode::Down if idx + 1 < rules_len => {
                    self.rules.selected_rule_index = Some(idx + 1);
                    return Some(self.client.atomic_move_rule(idx, idx + 1));
                }
                _ => {}
            }
        }
        if !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            let rules_len = self.parsed_routing().map_or(0, |r| r.rules.len());
            let idx = self
                .rules
                .selected_rule_index
                .unwrap_or(0)
                .min(rules_len.saturating_sub(1));
            match key.code {
                KeyCode::Char('e') => {
                    self.client.cycle_rules_subview();
                    return Some(Input::Idle);
                }
                KeyCode::Char('H') => return Some(self.client.open_history_picker()),
                KeyCode::Char('t') => {
                    self.client.pane_focus = PaneFocus::Right;
                    self.rule_sim_focus = true;
                    return Some(Input::Idle);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if self.client.pane_focus == PaneFocus::Left && rules_len > 0 {
                        self.rules.selected_rule_index = Some(idx.saturating_sub(1));
                    }
                    return Some(Input::Idle);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if self.client.pane_focus == PaneFocus::Left && rules_len > 0 {
                        self.rules.selected_rule_index = Some((idx + 1).min(rules_len - 1));
                    }
                    return Some(Input::Idle);
                }
                KeyCode::Char('J') if idx + 1 < rules_len => {
                    self.rules.selected_rule_index = Some(idx + 1);
                    return Some(self.client.atomic_move_rule(idx, idx + 1));
                }
                KeyCode::Char('K') if idx > 0 && idx < rules_len => {
                    self.rules.selected_rule_index = Some(idx - 1);
                    return Some(self.client.atomic_move_rule(idx, idx - 1));
                }
                KeyCode::Char('d') if idx < rules_len => {
                    self.rules.selected_rule_index = Some(idx.saturating_sub(1));
                    return Some(self.client.atomic_delete_rule(idx));
                }
                KeyCode::Char('n') => {
                    self.rules.subview = RulesSubview::Toml;
                    if let Some(editor) = self.rule_editor.as_mut() {
                        let _ = editor.key(key);
                    }
                    self.rules.dry_run.mark_dirty();
                    return Some(Input::Idle);
                }
                KeyCode::Enter => {
                    if self.client.pane_focus == PaneFocus::Right {
                        self.rule_sim_focus = true;
                    } else if rules_len > 0 {
                        self.client.pane_focus = PaneFocus::Right;
                    }
                    return Some(Input::Idle);
                }
                _ => {}
            }
        }
        None
    }

    pub(super) fn render_rules_view(&self, f: &mut Frame<'_>, area: Rect) {
        let Some(core) = self.active_core() else {
            let block = self.pane_card("路由分流规则", true);
            let inner = block.inner(area);
            f.render_widget(block, area);
            crate::kit::widgets::empty_state(
                f,
                inner,
                "尚未创建配置档 · 按 6 进入配置档管理",
                None,
            );
            return;
        };
        if area.width < 4 || area.height < 3 {
            return;
        }
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);
        let editor_ref = self
            .rule_editor
            .as_ref()
            .filter(|e| e.name == core.instance.name);
        let bytes = editor_ref.map_or(0, |e| e.text().len());
        let file_label = format!(
            "{}.routing.toml ({}/480K)",
            core.instance.name,
            (bytes / 1024).max(usize::from(bytes > 0))
        );
        let subview = self.rules.subview;
        let tab_line = Line::from(vec![
            Span::raw(" "),
            Span::styled(
                if subview == RulesSubview::Structured {
                    "[● 结构化视图]"
                } else {
                    " ○ 结构化视图 "
                },
                crate::kit::theme::chip(subview == RulesSubview::Structured, false),
            ),
            Span::styled(" │ ", crate::kit::theme::separator()),
            Span::styled(
                if subview == RulesSubview::Toml {
                    "[● TOML 源码]"
                } else {
                    " ○ TOML 源码 "
                },
                crate::kit::theme::chip(subview == RulesSubview::Toml, false),
            ),
            Span::styled(" │ ", crate::kit::theme::separator()),
            Span::styled(
                if subview == RulesSubview::Diff {
                    "[● 变更 Diff]"
                } else {
                    " ○ 变更 Diff "
                },
                crate::kit::theme::chip(subview == RulesSubview::Diff, false),
            ),
            Span::styled(format!("   {file_label}  "), Style::default().fg(MUTED)),
            Span::styled("[H] 历史回滚", crate::kit::theme::key()),
        ]);
        f.render_widget(Paragraph::new(tab_line), rows[0]);

        match subview {
            RulesSubview::Toml => {
                if let Some(editor) = editor_ref {
                    crate::editor::render(editor, f, rows[1]);
                } else {
                    let block = self.pane_card("TOML 源码", true);
                    let inner = block.inner(rows[1]);
                    f.render_widget(block, rows[1]);
                    crate::kit::widgets::empty_state(f, inner, "正在加载路由规则…", None);
                }
            }
            RulesSubview::Diff => self.render_rules_diff(f, rows[1]),
            RulesSubview::Structured => self.render_rules_structured(f, rows[1], editor_ref),
        }
    }

    fn render_rules_diff(&self, f: &mut Frame<'_>, area: Rect) {
        let block = self.pane_card("变更对比 Diff (DryRunSave)", true);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if self.rules.dry_run.in_flight {
            crate::kit::widgets::empty_state(
                f,
                inner,
                &format!("{} 正在校验配置变更并生成 Diff…", self.spinner()),
                None,
            );
            return;
        }
        if let Some(outcome) = &self.rules.dry_run.outcome {
            let mut lines: Vec<Line<'static>> = Vec::new();
            lines.push(Line::styled(
                format!(" {} ({} bytes)", outcome.message, outcome.total_bytes),
                Style::default().add_modifier(Modifier::BOLD),
            ));
            for err in &outcome.errors {
                lines.push(Line::styled(
                    format!(" ✕ {err}"),
                    Style::default().fg(Tone::Danger.color()),
                ));
            }
            for diff in &outcome.diffs {
                let label = diff
                    .path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| format!("{:?}", diff.scope));
                lines.push(Line::styled(
                    format!(" --- {label} ({} bytes) ---", diff.bytes),
                    Style::default().fg(MUTED),
                ));
                for line in diff.diff.lines() {
                    let color = if line.starts_with('+') {
                        Color::Green
                    } else if line.starts_with('-') {
                        Color::Red
                    } else {
                        MUTED
                    };
                    lines.push(Line::styled(format!(" {line}"), Style::default().fg(color)));
                }
            }
            if outcome.diffs.is_empty() && outcome.errors.is_empty() {
                lines.push(Line::styled(" 暂无待写入的配置差异", Style::default().fg(MUTED)));
            }
            f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        } else {
            crate::kit::widgets::empty_state(
                f,
                inner,
                "暂无未保存修改",
                Some("修改规则后自动生成变更影响评估与 Diff · 按 e 切换视图"),
            );
        }
    }

    fn render_rules_structured(
        &self,
        f: &mut Frame<'_>,
        area: Rect,
        editor_ref: Option<&Editor>,
    ) {
        let (left_area, right_area, _) = crate::kit::layout::split_dual_pane(
            area,
            self.client.pane_focus == PaneFocus::Left,
        );
        let parsed = editor_ref.and_then(|e| toml::from_str::<RoutingConfig>(&e.text()).ok());
        let rules_count = parsed.as_ref().map_or(0, |r| r.rules.len());
        let selected_idx = self
            .rules
            .selected_rule_index
            .unwrap_or(0)
            .min(rules_count.saturating_sub(1));

        if let Some(left) = left_area {
            let block = self.pane_card("路由分流规则 (自上而下匹配)", true);
            let inner = block.inner(left);
            f.render_widget(block, left);
            if let Some(routing) = &parsed {
                let parts =
                    Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).split(inner);
                let mut items: Vec<ListItem> = routing
                    .rules
                    .iter()
                    .enumerate()
                    .map(|(i, rule)| {
                        let action_label = rule_action_label(&rule.action);
                        let summary = format!("{} {}", rule_kind_label(&rule.kind), rule.value);
                        let left_w = (parts[0].width as usize).saturating_sub(18).max(8);
                        ListItem::new(Line::from(vec![
                            Span::styled(format!(" {:>2} ", i + 1), Style::default().fg(MUTED)),
                            Span::raw(crate::kit::text::fit_column(&summary, left_w)),
                            Span::styled(" → ", crate::kit::theme::separator()),
                            Span::styled(
                                action_label,
                                Style::default().fg(crate::theme::exit_color(&rule.action)),
                            ),
                        ]))
                    })
                    .collect();
                items.push(ListItem::new(Line::from(vec![
                    Span::styled(
                        format!(" {:>2} ", routing.rules.len() + 1),
                        Style::default().fg(MUTED),
                    ),
                    Span::styled("默认兜底规则 (MATCH)", Style::default().fg(MUTED)),
                    Span::styled(" → ", crate::kit::theme::separator()),
                    Span::styled(
                        rule_action_label(&routing.default_action),
                        Style::default().fg(BLUE),
                    ),
                ])));
                let mut state = ListState::default()
                    .with_selected((!items.is_empty()).then_some(selected_idx));
                f.render_stateful_widget(
                    List::new(items)
                        .highlight_style(crate::theme::selected())
                        .highlight_symbol("▸"),
                    parts[0],
                    &mut state,
                );
                let footer = vec![
                    Line::from(crate::theme::key_hints(" [n] 新增规则  [d] 删除选中项")),
                    Line::from(crate::theme::key_hints(" [J/K] 或 Alt-↑↓ 调整匹配优先级")),
                ];
                f.render_widget(Paragraph::new(footer), parts[1]);
            } else if editor_ref.is_none() {
                crate::kit::widgets::empty_state(f, inner, "正在加载路由规则…", None);
            } else {
                crate::kit::widgets::empty_state(
                    f,
                    inner,
                    "当前路由文件无法解析为结构化规则",
                    Some("按 e 切换至 TOML 源码视图排查"),
                );
            }
        }

        if let Some(right) = right_area {
            let selected_rule = parsed
                .as_ref()
                .and_then(|r| r.rules.get(selected_idx));
            let title = if let Some(rule) = selected_rule {
                format!("编辑规则 #{} · {}", selected_idx + 1, rule.value)
            } else {
                "规则详情与路由匹配验证".to_owned()
            };
            let block = self.pane_card(&title, false);
            let inner = block.inner(right);
            f.render_widget(block, right);
            if inner.width < 4 || inner.height == 0 {
                return;
            }
            let mut lines: Vec<Line<'static>> = Vec::new();
            if let Some(rule) = selected_rule {
                lines.push(Line::from(vec![
                    Span::styled(" 匹配类型 : ", crate::kit::theme::label()),
                    Span::styled(
                        format!("[ {} ▾ ]", rule_kind_label(&rule.kind)),
                        Style::default().fg(Color::Cyan),
                    ),
                    Span::styled("   值: ", crate::kit::theme::label()),
                    Span::raw(format!("[ {} ]", rule.value)),
                ]));
                lines.push(Line::from(vec![
                    Span::styled(" 目标策略 : ", crate::kit::theme::label()),
                    Span::styled(
                        format!("[ {} ▾ ]", rule_action_label(&rule.action)),
                        Style::default().fg(BLUE),
                    ),
                ]));
            } else {
                lines.push(Line::styled(
                    " 选择左侧规则可查看详情，或按 n 新增路由规则。",
                    Style::default().fg(MUTED),
                ));
            }
            lines.push(Line::styled(
                format!(" {}", "─".repeat(inner.width.saturating_sub(2) as usize)),
                crate::kit::theme::separator(),
            ));
            lines.push(Line::styled(
                " 路由匹配验证 (ExplainRoute 模拟测试)",
                Style::default().add_modifier(Modifier::BOLD),
            ));
            let cursor = if self.rule_sim_focus { "▏" } else { "" };
            let sim_display = if self.rules.simulator.input.is_empty() && !self.rule_sim_focus {
                "api.github.com (按 t 输入)".to_owned()
            } else {
                format!("{}{cursor}", self.rules.simulator.input)
            };
            lines.push(Line::from(vec![
                Span::styled("  目标域名或真实 IP: ", crate::kit::theme::label()),
                Span::styled(
                    format!("[ {sim_display} ]"),
                    if self.rule_sim_focus {
                        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    },
                ),
                Span::styled(" Enter", crate::kit::theme::key()),
            ]));
            lines.push(Line::styled(
                "  (自动校验并拦截误输入的 Fake-IP 198.18.0.0/15)",
                Style::default().fg(MUTED),
            ));
            if self.rules.simulator.loading {
                lines.push(Line::styled(
                    format!("  {} 正在模拟路由匹配…", self.spinner()),
                    Style::default().fg(Tone::Warning.color()),
                ));
            } else if let Some(err) = &self.rules.simulator.error {
                lines.push(Line::styled(
                    format!("  ⚠ {err}"),
                    Style::default().fg(Tone::Danger.color()),
                ));
            } else if let Some(res) = &self.rules.simulator.result {
                let rule_desc = res
                    .rule_number
                    .map(|n| format!("命中规则 #{n}"))
                    .unwrap_or_else(|| format!("默认规则 ({})", res.default_action));
                lines.push(Line::styled(
                    format!("  ▶ 匹配结果: {rule_desc} · 经 {} 转发", res.path),
                    Style::default().fg(Tone::Success.color()),
                ));
            }
            lines.push(Line::raw(""));
            lines.push(Line::from(crate::theme::key_hints(
                " e 切换为 TOML 源码视图 · Ctrl-E 外部$EDITOR · H 历史回滚",
            )));
            f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }
    }

    pub(super) fn key_history_picker_layer(&mut self, key: event::KeyEvent) -> Handled {
        if !self.persistent_rollback.picker_open {
            return Handled::Pass;
        }
        let count = self.persistent_rollback.revisions.len();
        match key.code {
            KeyCode::Esc => {
                self.persistent_rollback.picker_open = false;
                return Handled::Consumed(Input::Idle);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.persistent_rollback.selected =
                    self.persistent_rollback.selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') if count > 0 => {
                self.persistent_rollback.selected =
                    (self.persistent_rollback.selected + 1).min(count - 1);
            }
            KeyCode::Enter => {
                if let (Some(name), Some(rev)) = (
                    self.persistent_rollback.instance.clone(),
                    self.persistent_rollback.selected_revision().cloned(),
                ) {
                    self.persistent_rollback.picker_open = false;
                    return Handled::Consumed(Input::Run(
                        Action::Rollback {
                            name,
                            revision: rev.revision,
                        },
                        None,
                    ));
                }
            }
            _ => {}
        }
        Handled::Consumed(Input::Idle)
    }

    pub(super) fn render_history_picker(&self, f: &mut Frame<'_>) {
        if !self.persistent_rollback.picker_open {
            return;
        }
        let popup = crate::kit::layout::popup(
            f.area(),
            68,
            14,
            crate::kit::layout::Anchor::Center,
        );
        crate::kit::layout::clear_popup(f, popup);
        let block = crate::kit::Panel::new(" 配置修订历史回滚 (ConfigHistory) ")
            .focused(true)
            .hints(Line::from(crate::theme::key_hints(
                " ↑↓选择版本 · Enter回滚并热重载 · Esc关闭 ",
            )))
            .block();
        let inner = block.inner(popup);
        f.render_widget(block, popup);
        if self.persistent_rollback.loading {
            crate::kit::widgets::empty_state(
                f,
                inner,
                &format!("{} 正在加载配置历史快照…", self.spinner()),
                None,
            );
            return;
        }
        if let Some(err) = &self.persistent_rollback.error {
            crate::kit::widgets::empty_state(f, inner, err, None);
            return;
        }
        if self.persistent_rollback.revisions.is_empty() {
            crate::kit::widgets::empty_state(f, inner, "暂无可回滚的历史修订版本", None);
            return;
        }
        let items: Vec<ListItem> = self
            .persistent_rollback
            .revisions
            .iter()
            .map(|rev| {
                let ts = i64::try_from(rev.created_at_ms)
                    .ok()
                    .and_then(chrono::DateTime::from_timestamp_millis)
                    .map(|dt| dt.with_timezone(&chrono::Local).format("%m-%d %H:%M:%S").to_string())
                    .unwrap_or_else(|| "—".into());
                ListItem::new(Line::from(vec![
                    Span::styled(
                        format!(" #{} ", rev.revision),
                        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("{ts} "), Style::default().fg(MUTED)),
                    Span::raw(format!("{} ({})", rev.summary, rev.files.join(", "))),
                ]))
            })
            .collect();
        let mut state = ListState::default().with_selected(Some(
            self.persistent_rollback
                .selected
                .min(items.len().saturating_sub(1)),
        ));
        f.render_stateful_widget(
            List::new(items)
                .highlight_style(crate::theme::selected())
                .highlight_symbol("▸"),
            inner,
            &mut state,
        );
    }
}

fn rule_kind_label(kind: &str) -> &str {
    match kind {
        "domain_suffix" => "域名后缀",
        "domain_exact" => "精确域名",
        "domain_keyword" => "域名关键字",
        "domain_regex" => "域名正则",
        "geoip" => "GeoIP 国家/地区",
        "ip_cidr" => "IP CIDR",
        "process_name" => "进程名",
        "process_path" => "进程路径",
        "rule_set" => "规则集",
        other => other,
    }
}

fn rule_action_label(action: &str) -> String {
    if action == "direct" {
        "DIRECT (直连)".into()
    } else if action == "block" {
        "REJECT (拦截)".into()
    } else if let Some(tag) = action.strip_prefix("proxy:") {
        tag.to_owned()
    } else {
        action.to_owned()
    }
}
