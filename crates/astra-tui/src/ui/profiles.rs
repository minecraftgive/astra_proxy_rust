//! View 6: `6:配置档 (Profiles)` — pure-client profile list + `InspectProfile` handover report.
use super::dashboard::{Target, MUTED};
use super::*;
use crate::client::navigation::PaneFocus;
use crate::kit::theme::Tone;
use ratatui::{layout::Rect, style::Modifier};

impl Ui {
    pub(super) fn filtered_profile_indices(&self) -> Vec<usize> {
        let query = self.profiles.filter.trim().to_ascii_lowercase();
        self.rows()
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                query.is_empty()
                    || row.instance.name.to_ascii_lowercase().contains(&query)
                    || row
                        .instance
                        .config
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .contains(&query)
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub(super) fn key_profiles_focus(&mut self, key: event::KeyEvent) -> Input {
        if self.profiles.filtering {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => self.profiles.filtering = false,
                KeyCode::Backspace => {
                    self.profiles.filter.pop();
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.profiles.filter.clear();
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.profiles.filter.push(c);
                }
                _ => {}
            }
            return Input::Idle;
        }

        let visible = self.filtered_profile_indices();
        let count = self.rows().len();
        if count > 0 {
            self.selected_profile = self.selected_profile.min(count - 1);
        } else {
            self.selected_profile = 0;
        }
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        let no_ctrl_alt = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') if no_ctrl_alt => {
                if let Some(pos) = visible.iter().position(|&i| i == self.selected_profile) {
                    if pos > 0 {
                        return self.client.select_profile_index(visible[pos - 1]);
                    }
                } else if let Some(&first) = visible.first() {
                    return self.client.select_profile_index(first);
                }
            }
            KeyCode::Down | KeyCode::Char('j') if no_ctrl_alt => {
                if let Some(pos) = visible.iter().position(|&i| i == self.selected_profile) {
                    if pos + 1 < visible.len() {
                        return self.client.select_profile_index(visible[pos + 1]);
                    }
                } else if let Some(&first) = visible.first() {
                    return self.client.select_profile_index(first);
                }
            }
            KeyCode::Home => {
                if let Some(&first) = visible.first() {
                    return self.client.select_profile_index(first);
                }
            }
            KeyCode::End | KeyCode::Char('G') if no_ctrl_alt => {
                if let Some(&last) = visible.last() {
                    return self.client.select_profile_index(last);
                }
            }
            KeyCode::PageDown => {
                let next = (self.selected_profile + self.profile_viewport.get().max(1))
                    .min(count.saturating_sub(1));
                return self.client.select_profile_index(next);
            }
            KeyCode::Char('d') if ctrl => {
                let next = (self.selected_profile + self.profile_viewport.get().max(1))
                    .min(count.saturating_sub(1));
                return self.client.select_profile_index(next);
            }
            KeyCode::PageUp => {
                let next = self
                    .selected_profile
                    .saturating_sub(self.profile_viewport.get().max(1));
                return self.client.select_profile_index(next);
            }
            KeyCode::Char('u') if ctrl => {
                let next = self
                    .selected_profile
                    .saturating_sub(self.profile_viewport.get().max(1));
                return self.client.select_profile_index(next);
            }
            KeyCode::Char('n') if no_ctrl_alt => {
                self.prompt(Prompt::AddName);
            }
            KeyCode::Char('i') if no_ctrl_alt => {
                self.open_wizard();
            }
            KeyCode::Enter if self.selected().is_some() => {
                return self.client.activate_selected_profile(false);
            }
            KeyCode::Char('F') if self.selected().is_some() && no_ctrl_alt => {
                return self.client.activate_selected_profile(true);
            }
            KeyCode::Char('a') if self.selected().is_some() && no_ctrl_alt => {
                return self.client.toggle_selected_autostart();
            }
            KeyCode::Char(c) if self.selected().is_some() && no_ctrl_alt => {
                let operation = match c {
                    'e' => Operation::Edit,
                    'o' => Operation::Config,
                    'y' => Operation::Copy,
                    'c' => {
                        return self
                            .client
                            .profile_action(crate::client::intents::ProfileAction::Toggle);
                    }
                    'r' => Operation::Reload,
                    'R' => Operation::Restart,
                    'd' => Operation::Remove,
                    _ => return Input::Idle,
                };
                return self.operation(operation);
            }
            _ => {}
        }
        Input::Idle
    }

    pub(super) fn render_profiles_dual(&self, f: &mut Frame<'_>, area: Rect) {
        let (left_area, right_area, _) = crate::kit::layout::split_dual_pane(
            area,
            self.client.pane_focus == PaneFocus::Left,
        );
        if let Some(left) = left_area {
            self.render_profiles_left(f, left);
        }
        if let Some(right) = right_area {
            self.render_profiles_right(f, right);
        }
    }

    fn render_profiles_left(&self, f: &mut Frame<'_>, area: Rect) {
        let active = self.active_core().map(|r| r.instance.name.clone());
        let visible_indices = self.filtered_profile_indices();
        let items: Vec<ListItem> = visible_indices
            .iter()
            .filter_map(|&idx| self.rows().get(idx))
            .map(|row| {
                let color = crate::theme::state_color(&row.state);
                let details = self.details.get(&row.instance.name);
                let is_active = active.as_deref() == Some(&row.instance.name);
                let is_stale = row.state.starts_with("Exited")
                    || row.state.starts_with("Unresponsive")
                    || row.state.starts_with("Failed");
                let glyph = if is_stale {
                    "!"
                } else if row.pid.is_some() {
                    "●"
                } else {
                    "○"
                };
                let mut first_spans = vec![
                    Span::styled(format!(" {glyph} "), Style::default().fg(color)),
                    Span::styled(
                        format!("{}  ", row.instance.name),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                ];
                if is_active {
                    first_spans.push(crate::kit::widgets::badge("当前", Tone::Accent));
                    first_spans.push(Span::raw(" "));
                }
                if is_stale {
                    first_spans.push(crate::kit::widgets::badge("异常", Tone::Danger));
                }
                let status_line = if is_stale {
                    "   上次异常退出 · [F]接管".to_owned()
                } else {
                    let state_word = if row.pid.is_some() { "运行中" } else { "已停止" };
                    let modes = details
                        .map(|d| d.modes.join(" + "))
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            details.and_then(|d| d.listeners.first().cloned())
                        })
                        .unwrap_or_else(|| "默认入站".into());
                    format!("   {state_word} · {modes}")
                };
                ListItem::new(Text::from(vec![
                    Line::from(first_spans),
                    Line::styled(status_line, Style::default().fg(MUTED)),
                ]))
            })
            .collect();

        let title = format!("客户端配置档 ({})", self.rows().len());
        let block = self.pane_card(&title, true);
        let content = block.inner(area);
        f.render_widget(block, area);
        if content.width < 4 || content.height == 0 {
            return;
        }
        let parts =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(content);
        let filter_text = if self.profiles.filtering {
            format!(" /{}▏", self.profiles.filter)
        } else if self.profiles.filter.is_empty() {
            " / 搜索配置档...".to_owned()
        } else {
            format!(" / 过滤: {} (Esc清空)", self.profiles.filter)
        };
        f.render_widget(
            Paragraph::new(Span::styled(
                filter_text,
                if self.profiles.filtering {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default().fg(MUTED)
                },
            )),
            parts[0],
        );

        let count = items.len();
        if count == 0 {
            crate::kit::widgets::empty_state(
                f,
                parts[1],
                "尚未创建配置档",
                Some("n 新建引导 · i 导入配置 · : 命令面板"),
            );
            return;
        }
        let selected_pos = visible_indices
            .iter()
            .position(|&i| i == self.selected_profile)
            .unwrap_or(0);
        let mut state = ListState::default().with_selected(Some(selected_pos));
        let rows = crate::kit::SelectableList::render(
            f,
            List::new(items)
                .highlight_style(crate::theme::selected())
                .highlight_symbol("▸"),
            parts[1],
            parts[1],
            &mut state,
            count,
            2,
        );
        self.profile_viewport.set(rows.visible_capacity);
        self.hits.borrow_mut().bind_rows(&rows, Target::Row);
    }

    fn render_profiles_right(&self, f: &mut Frame<'_>, area: Rect) {
        let Some(row) = self.selected() else {
            let block = self.pane_card("切换预检报告", false);
            let inner = block.inner(area);
            f.render_widget(block, area);
            crate::kit::widgets::empty_state(f, inner, "选择左侧配置档查看预检报告", None);
            return;
        };
        let title = format!("{} · 切换预检报告", row.instance.name);
        let block = self.pane_card(&title, false);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width < 4 || inner.height == 0 {
            return;
        }
        let mut lines: Vec<Line<'static>> = Vec::new();
        let active_name = self.active_core().map(|r| r.instance.name.as_str());
        let inspection = self
            .profiles
            .inspection
            .as_ref()
            .filter(|i| i.instance == row.instance.name);

        lines.push(Line::styled(
            " 切换影响预检",
            Style::default().add_modifier(Modifier::BOLD),
        ));
        if self.profiles.inspect_loading && inspection.is_none() {
            lines.push(Line::styled(
                format!("  {} 正在静态预检配置与端口交接…", self.spinner()),
                Style::default().fg(Tone::Warning.color()),
            ));
        } else if let Some(info) = inspection {
            let kb = (info.config_bytes / 1024).max(usize::from(info.config_bytes > 0));
            let limit_kb = (info.limit_bytes / 1024).max(480);
            if info.valid {
                lines.push(Line::styled(
                    format!("  • 配置校验: ✓ 通过 ({kb} KiB / {limit_kb} KiB)"),
                    Style::default().fg(Tone::Success.color()),
                ));
            } else {
                lines.push(Line::styled(
                    format!(
                        "  • 配置校验: ✕ {}",
                        info.validation_error.as_deref().unwrap_or("校验失败")
                    ),
                    Style::default().fg(Tone::Danger.color()),
                ));
            }
            if !info.port_conflicts.is_empty() {
                for conflict in &info.port_conflicts {
                    lines.push(Line::styled(
                        format!(
                            "  • 端口冲突: ✕ :{} ({}) 被 {} (PID {}) 占用",
                            conflict.port,
                            conflict.listener,
                            conflict.occupant_name.as_deref().unwrap_or("外部进程"),
                            conflict
                                .occupant_pid
                                .map_or_else(|| "?".into(), |p| p.to_string())
                        ),
                        Style::default().fg(Tone::Danger.color()),
                    ));
                }
            } else if !info.handoff_ports.is_empty() {
                let ports = info
                    .handoff_ports
                    .iter()
                    .map(|p| format!(":{p}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let prev = active_name.unwrap_or("当前配置档");
                lines.push(Line::raw(format!(
                    "  • 端口交接: 共用 {ports}，切换时将原子停用 {prev} 并平滑移交"
                )));
            } else {
                let ports = if info.ports.is_empty() {
                    "无冲突".to_owned()
                } else {
                    info.ports
                        .iter()
                        .map(|p| format!(":{p}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                lines.push(Line::raw(format!("  • 端口交接: 独立监听 ({ports})")));
            }
            lines.push(Line::raw(format!(
                "  • 权限需求: {}",
                if info.requires_elevation {
                    "需要管理员 TUN 提权"
                } else {
                    "仅需系统代理权限 (无需管理员 TUN 提权)"
                }
            )));
            lines.push(Line::styled(
                format!(" {}", "─".repeat(inner.width.saturating_sub(2) as usize)),
                crate::kit::theme::separator(),
            ));
            lines.push(Line::styled(
                " 静态拓扑概览",
                Style::default().add_modifier(Modifier::BOLD),
            ));
            lines.push(Line::raw(format!(
                "  • 配置文件: {}",
                info.config_path.display()
            )));
            lines.push(Line::raw(format!(
                "  • 配置规模: {} 个策略组 · {} 个节点 · {} 条分流规则",
                info.group_count, info.node_count, info.rule_count
            )));
            lines.push(Line::raw(format!(
                "  • 开机自启: {} (按 [a] 切换开机静默自启)",
                if info.auto_start {
                    "[● 已启用]"
                } else {
                    "[○ 未启用]"
                }
            )));
        } else if let Some(details) = self.details.get(&row.instance.name) {
            lines.push(Line::raw(format!(
                "  • 配置文件: {}",
                row.instance.config.display()
            )));
            lines.push(Line::raw(format!(
                "  • 监听端口: {}",
                if details.listeners.is_empty() {
                    "无".into()
                } else {
                    details.listeners.join(", ")
                }
            )));
            lines.push(Line::raw(format!(
                "  • 配置规模: {} 个节点 · {} 条分流规则",
                details.outbound_count, details.rules
            )));
            lines.push(Line::raw(format!(
                "  • 开机自启: {} (按 [a] 切换)",
                if details.auto_start {
                    "[● 已启用]"
                } else {
                    "[○ 未启用]"
                }
            )));
        }
        lines.push(Line::raw(""));
        lines.push(Line::from(crate::theme::key_hints(&format!(
            " Enter 平滑切换并激活 {} · F 接管异常会话",
            row.instance.name
        ))));
        lines.push(Line::from(crate::theme::key_hints(
            " y 克隆副本 · o 重新绑定文件 · d 从列表移除",
        )));
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    }
}
