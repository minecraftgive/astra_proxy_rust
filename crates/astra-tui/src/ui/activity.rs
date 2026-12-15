//! View 3: `3:活动 (Activity)` — `[● 连接] │ ○ DNS │ ○ 日志`, automatic right-pane
//! `InspectConnection`, and quick top-inserted routing rules (`m`, `p`, `o`, `b`, `x`, `e`, `L`).
use super::dashboard::MUTED;
use super::*;
use crate::client::activity::{ActivitySubview, QuickRuleAction, QuickRuleDimension};
use crate::client::navigation::PaneFocus;
use crate::kit::theme::Tone;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::Modifier,
};

impl Ui {
    pub(super) fn activity_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        // Subview switching works across Connections / DNS / Logs (when not filtering/typing)
        if !self.text_input_active() && key.modifiers.is_empty() {
            match key.code {
                KeyCode::Char('[') => {
                    return Some(self.client.cycle_visible_activity_subview(-1));
                }
                KeyCode::Char(']') | KeyCode::Char('w') => {
                    return Some(self.client.cycle_visible_activity_subview(1));
                }
                _ => {}
            }
        }
        match self.activity.subview {
            ActivitySubview::Connections => self.activity_connections_key(key),
            ActivitySubview::Dns => self.dns_key(key),
            ActivitySubview::Logs => {
                if !self.text_input_active() && key.code == KeyCode::Char('L') {
                    if let Some(viewer) = self.viewer.as_mut() {
                        let mut k = key;
                        k.code = KeyCode::Char('v');
                        let cmd = viewer.key(k);
                        return Some(self.client.log_command(cmd));
                    }
                }
                None
            }
        }
    }

    fn activity_connections_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        if self.live_state.connection_filtering {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => self.live_state.connection_filtering = false,
                KeyCode::Backspace => {
                    self.live_state.connection_filter.pop();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.live_state.connection_filter.push(c);
                }
                _ => return Some(Input::Idle),
            }
            self.select_connection(0);
            return Some(self.client.inspect_selected_connection());
        }
        if !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            let count = self.connection_rows().len();
            match key.code {
                KeyCode::Char(' ') => return Some(self.toggle_live_pause()),
                KeyCode::Up | KeyCode::Char('k') => {
                    self.select_connection(self.live_state.connection_selection.saturating_sub(1));
                    return Some(self.client.inspect_selected_connection());
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.select_connection(
                        (self.live_state.connection_selection + 1).min(count.saturating_sub(1)),
                    );
                    return Some(self.client.inspect_selected_connection());
                }
                KeyCode::PageUp => {
                    self.select_connection(self.live_state.connection_selection.saturating_sub(10));
                    return Some(self.client.inspect_selected_connection());
                }
                KeyCode::PageDown => {
                    self.select_connection(
                        (self.live_state.connection_selection + 10).min(count.saturating_sub(1)),
                    );
                    return Some(self.client.inspect_selected_connection());
                }
                KeyCode::Home => {
                    self.select_connection(0);
                    return Some(self.client.inspect_selected_connection());
                }
                KeyCode::End | KeyCode::Char('G') => {
                    self.select_connection(count.saturating_sub(1));
                    return Some(self.client.inspect_selected_connection());
                }
                KeyCode::Char('m') => {
                    self.client.toggle_quick_rule_dimension();
                    return Some(Input::Idle);
                }
                KeyCode::Char('p') => {
                    return Some(self.client.quick_create_rule(QuickRuleAction::Proxy));
                }
                KeyCode::Char('o') => {
                    return Some(self.client.quick_create_rule(QuickRuleAction::Direct));
                }
                KeyCode::Char('b') => {
                    return Some(self.client.quick_create_rule(QuickRuleAction::Reject));
                }
                KeyCode::Char('e') => return Some(self.client.jump_to_inspected_rule()),
                KeyCode::Enter => {
                    if !self.toggle_connection_group() {
                        self.client.pane_focus = PaneFocus::Right;
                    }
                    return Some(self.client.inspect_selected_connection());
                }
                KeyCode::Char('x') | KeyCode::Delete => {
                    if let Some(id) = self.selected_connection().map(|c| c.id) {
                        return Some(self.runtime_action(astra_model::runtime::Command::Disconnect(
                            Some(id),
                        )));
                    }
                    if count > 0 {
                        self.message = t("Expand grouped target to close individual flows").into();
                    }
                    return Some(Input::Idle);
                }
                KeyCode::Char('X') if count > 0 => {
                    if let Some(row) = self.active_core() {
                        let (name, pid) = (row.instance.name.clone(), row.pid);
                        self.prompt(Prompt::CloseAll { name, pid });
                    }
                    return Some(Input::Idle);
                }
                KeyCode::Esc if !self.live_state.connection_filter.is_empty() => {
                    self.live_state.connection_filter.clear();
                    return Some(Input::Idle);
                }
                _ => {}
            }
        }
        None
    }

    pub(super) fn render_activity(&self, f: &mut Frame<'_>, area: Rect) {
        if area.width < 4 || area.height < 3 {
            return;
        }
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);
        let conn_count = self
            .connection_snapshot()
            .map_or(0, |s| s.active as usize);
        let dns_count = self.dns_live().map_or(0, |d| d.records.len());
        let sub = self.activity.subview;
        let paused = match sub {
            ActivitySubview::Connections => self.live_state.frozen.is_some(),
            ActivitySubview::Dns => self.dns_state.frozen.is_some(),
            ActivitySubview::Logs => self.viewer.as_ref().is_some_and(logs::Viewer::paused),
        };
        let filter_text = match sub {
            ActivitySubview::Connections => {
                if self.live_state.connection_filtering {
                    format!(" / 过滤: {}▏", self.live_state.connection_filter)
                } else if self.live_state.connection_filter.is_empty() {
                    " / 过滤: ________".into()
                } else {
                    format!(" / 过滤: {}", self.live_state.connection_filter)
                }
            }
            ActivitySubview::Dns => {
                if self.dns_state.filtering {
                    format!(" / 过滤: {}▏", self.dns_state.filter)
                } else if self.dns_state.filter.is_empty() {
                    " / 过滤: ________".into()
                } else {
                    format!(" / 过滤: {}", self.dns_state.filter)
                }
            }
            ActivitySubview::Logs => " / 搜索".into(),
        };
        let visible_subs = self.preferences.layout.visible_activity_subviews();
        let mut top_spans: Vec<Span<'static>> = vec![Span::raw(" ")];
        for (idx, &(_, sv)) in visible_subs.iter().enumerate() {
            if idx > 0 {
                top_spans.push(Span::styled(" │ ", crate::kit::theme::separator()));
            }
            let active = sub == sv;
            let label = match sv {
                ActivitySubview::Connections => {
                    if active {
                        format!("[● 连接 ({conn_count})]")
                    } else {
                        format!(" ○ 连接 ({conn_count}) ")
                    }
                }
                ActivitySubview::Dns => {
                    if active {
                        format!("[● DNS ({dns_count})]")
                    } else {
                        format!(" ○ DNS ({dns_count}) ")
                    }
                }
                ActivitySubview::Logs => {
                    if active {
                        "[● 日志 (Logs)]".to_owned()
                    } else {
                        " ○ 日志 (Logs) ".to_owned()
                    }
                }
            };
            top_spans.push(Span::styled(label, crate::kit::theme::chip(active, false)));
        }
        top_spans.push(Span::styled(
            format!("  {filter_text}   "),
            Style::default().fg(MUTED),
        ));
        top_spans.push(Span::styled(
            if paused {
                "⏸ 已暂停 (Space 恢复)"
            } else {
                "● 实时 (Space 暂停)"
            },
            Style::default().fg(if paused {
                Tone::Warning.color()
            } else {
                Tone::Success.color()
            }),
        ));
        let top_line = Line::from(top_spans);
        f.render_widget(Paragraph::new(top_line), rows[0]);

        match sub {
            ActivitySubview::Connections => self.render_activity_connections(f, rows[1]),
            ActivitySubview::Dns => self.render_dns(f, rows[1]),
            ActivitySubview::Logs => self.render_logs_page(f, rows[1]),
        }
    }

    fn render_activity_connections(&self, f: &mut Frame<'_>, area: Rect) {
        let Some(_snapshot) = self.connection_snapshot() else {
            let block = self.pane_card("活跃连接列表", true);
            let inner = block.inner(area);
            f.render_widget(block, area);
            crate::kit::widgets::empty_state(
                f,
                inner,
                "连接代理后在此实时查看活跃连接、命中规则与快速分流",
                Some("按 1 返回概览并按 c 连接"),
            );
            return;
        };

        let (left_area, right_area, _) = crate::kit::layout::split_dual_pane(
            area,
            self.client.pane_focus == PaneFocus::Left,
        );
        let conns = self.connection_rows();
        let selected_key = self.selected_connection_row_key();
        let selected_idx = conns
            .iter()
            .position(|r| Some(&r.key) == selected_key.as_ref());
        let selected_conn = selected_idx
            .and_then(|idx| conns.get(idx))
            .map(|r| &r.connection);

        if let Some(left) = left_area {
            let block = self.pane_card("活跃连接列表", true);
            let inner = block.inner(left);
            f.render_widget(block, left);
            if conns.is_empty() {
                crate::kit::widgets::empty_state(
                    f,
                    inner,
                    "暂无匹配的活跃连接",
                    Some("Esc 清空过滤"),
                );
            } else {
                let proc_w = 8;
                let out_w = 8;
                let host_w = (inner.width as usize)
                    .saturating_sub(proc_w + out_w + 6)
                    .max(8);
                let items: Vec<ListItem> = conns
                    .iter()
                    .map(|row| {
                        let c = &row.connection;
                        let proc_name = c
                            .process
                            .as_ref()
                            .map(|p| p.name.as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("—");
                        ListItem::new(Line::from(vec![
                            Span::styled(
                                format!(" {} ", crate::kit::text::fit_column(proc_name, proc_w)),
                                Style::default().fg(MUTED),
                            ),
                            Span::raw(crate::kit::text::fit_column(&row.label(), host_w)),
                            Span::raw(" "),
                            Span::styled(
                                crate::kit::text::fit_column(&c.outbound, out_w),
                                Style::default().fg(crate::theme::exit_color(&c.outbound)),
                            ),
                        ]))
                    })
                    .collect();
                let mut state = ListState::default().with_selected(selected_idx);
                f.render_stateful_widget(
                    List::new(items)
                        .highlight_style(crate::theme::selected())
                        .highlight_symbol("▸"),
                    inner,
                    &mut state,
                );
            }
        }

        if let Some(right) = right_area {
            let title = if let Some(c) = selected_conn {
                let proc_name = c
                    .process
                    .as_ref()
                    .map(|p| p.name.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Client");
                format!("{proc_name} → {}:{}", c.host, c.port)
            } else {
                "连接详情与快捷规则".to_owned()
            };
            let block = self.pane_card(&title, false);
            let inner = block.inner(right);
            f.render_widget(block, right);
            let Some(c) = selected_conn else {
                crate::kit::widgets::empty_state(f, inner, "选择左侧连接查看详细链路与规则命中", None);
                return;
            };
            let inspected = self
                .activity
                .inspected
                .as_ref()
                .filter(|info| info.connection.id == c.id);
            let proc_desc = inspected
                .and_then(|i| i.connection.process.as_ref())
                .or(c.process.as_ref())
                .map(|p| format!("{} (PID {})", p.name, p.pid))
                .unwrap_or_else(|| "未知进程".into());
            let chain_text = inspected
                .and_then(|i| i.chain.as_ref())
                .or_else(|| {
                    self.runtime
                        .telemetry
                        .as_ref()
                        .and_then(|t| t.chains.as_ref())
                        .and_then(|chains| chains.connections.get(&c.id))
                })
                .map(|ch| {
                    ch.hops
                        .iter()
                        .map(|h| h.name.as_str())
                        .collect::<Vec<_>>()
                        .join(" → ")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| c.outbound.clone());
            let mapping_text = match (
                inspected.and_then(|i| i.fake_ip),
                inspected.and_then(|i| i.real_destination.as_deref()),
            ) {
                (Some(fake), Some(real)) => format!("Fake-IP {fake} ⇄ {real}"),
                (Some(fake), None) => format!("Fake-IP {fake} ⇄ {}:{}", c.host, c.port),
                (None, Some(real)) => format!("{}:{} ⇄ {real}", c.host, c.port),
                (None, None) => format!("{}:{} ({})", c.host, c.port, c.network),
            };
            let rule_text = if let Some(info) = inspected {
                match (info.rule_number, info.rule_summary.as_deref()) {
                    (Some(n), Some(sum)) => format!("规则 #{n} · {sum}"),
                    (Some(n), None) => format!("规则 #{n}"),
                    (None, Some(sum)) => sum.to_owned(),
                    (None, None) => "默认兜底规则 (MATCH)".to_owned(),
                }
            } else if self.activity.inspect_loading {
                format!("{} 正在查询连接详情…", self.spinner())
            } else {
                "按 ↑↓ 选择以查询命中规则".to_owned()
            };

            let domain_preview = inspected
                .and_then(|i| i.original_domain.as_deref())
                .unwrap_or(c.host.as_str());
            let suffix_preview = crate::client::activity::extract_domain_suffix(domain_preview)
                .unwrap_or_else(|| domain_preview.to_owned());
            let proc_preview = inspected
                .and_then(|i| i.connection.process.as_ref())
                .or(c.process.as_ref())
                .map(|p| p.name.as_str())
                .unwrap_or("无进程信息");
            let is_suffix = self.activity.quick_rule_dimension == QuickRuleDimension::DomainSuffix;

            let mut lines = vec![
                Line::from(vec![
                    Span::styled(" 转发链路 : ", crate::kit::theme::label()),
                    Span::raw(format!("{proc_desc} → {} → {chain_text}", c.inbound)),
                ]),
                Line::from(vec![
                    Span::styled(" 地址映射 : ", crate::kit::theme::label()),
                    Span::raw(mapping_text),
                ]),
                Line::from(vec![
                    Span::styled(" 命中规则 : ", crate::kit::theme::label()),
                    Span::styled(rule_text, Style::default().fg(Color::Cyan)),
                ]),
                Line::from(vec![
                    Span::styled(" 流量统计 : ", crate::kit::theme::label()),
                    Span::styled(
                        format!("↑ {}  ", super::live::bytes(c.upload)),
                        Style::default().fg(crate::kit::theme::UPLOAD),
                    ),
                    Span::styled(
                        format!("↓ {}  ", super::live::bytes(c.download)),
                        Style::default().fg(crate::kit::theme::DOWNLOAD),
                    ),
                    Span::styled(
                        format!("│  持续 {}", crate::client::format::duration(c.elapsed_ms / 1000)),
                        Style::default().fg(MUTED),
                    ),
                ]),
                Line::styled(
                    format!(" {}", "─".repeat(inner.width.saturating_sub(2) as usize)),
                    crate::kit::theme::separator(),
                ),
                Line::styled(
                    " 快捷创建路由规则 (置顶写入并立即热重载)",
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Line::from(vec![
                    Span::styled("  匹配维度 [m]: ", crate::kit::theme::label()),
                    Span::styled(
                        if is_suffix {
                            format!("[● 域名后缀 {suffix_preview}]")
                        } else {
                            format!(" ○ 域名后缀 {suffix_preview} ")
                        },
                        crate::kit::theme::chip(is_suffix, false),
                    ),
                    Span::raw(" "),
                    Span::styled(
                        if !is_suffix {
                            format!("[● 进程名 {proc_preview}]")
                        } else {
                            format!(" ○ 进程名 {proc_preview} ")
                        },
                        crate::kit::theme::chip(!is_suffix, false),
                    ),
                ]),
                Line::raw(""),
                Line::from(crate::theme::key_hints(
                    "  p 设为代理 (PROXY) · o 设为直连 (DIRECT)",
                )),
                Line::from(crate::theme::key_hints(
                    "  b 设为拦截 (REJECT) · x 仅终止当前连接",
                )),
            ];
            if let Some(rule_no) = inspected.and_then(|i| i.rule_number) {
                lines.push(Line::from(crate::theme::key_hints(&format!(
                    "  e 定位至规则 #{rule_no} 编辑"
                ))));
            }
            f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }
    }
}
