//! View 2: `2:节点 (Proxies)` — dual-pane Proxy Groups / Nodes, Auto-Select,
//! `t`/`T`/`s`/`U`, chain path preview with QUIC hop-1 constraint, ChainEditor modal,
//! and `w` subview switch to Sources.
use super::dashboard::{BLUE, MUTED};
use super::layers::Handled;
use super::*;
use crate::client::navigation::PaneFocus;
use crate::client::proxies::ProxiesSubview;
use crate::kit::theme::Tone;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::Modifier,
};

impl Ui {
    pub(super) fn proxies_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        if self.proxies.filtering {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => self.proxies.filtering = false,
                KeyCode::Backspace => {
                    self.proxies.filter.pop();
                    self.proxies.member_selection = 0;
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.proxies.filter.clear();
                    self.proxies.member_selection = 0;
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.proxies.filter.push(c);
                    self.proxies.member_selection = 0;
                }
                _ => {}
            }
            return Some(Input::Idle);
        }
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('r') {
            if self.proxies.subview == ProxiesSubview::Sources {
                return Some(
                    self.client
                        .editor_action(crate::client::intents::EditorAction::UpdateSubscriptions),
                );
            }
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        match key.code {
            KeyCode::Char('w') => {
                self.client.toggle_proxies_subview();
                return Some(Input::Idle);
            }
            KeyCode::Char('[') if self.proxies.subview == ProxiesSubview::Sources => {
                return Some(
                    self.client
                        .editor_action(crate::client::intents::EditorAction::PrevNodeSource),
                );
            }
            KeyCode::Char(']') if self.proxies.subview == ProxiesSubview::Sources => {
                return Some(
                    self.client
                        .editor_action(crate::client::intents::EditorAction::NextNodeSource),
                );
            }
            KeyCode::Char('A') if self.proxies.subview == ProxiesSubview::Sources => {
                return Some(
                    self.client
                        .editor_action(crate::client::intents::EditorAction::AttachNodeFile),
                );
            }
            KeyCode::Char('S') if self.proxies.subview == ProxiesSubview::Sources => {
                return Some(self.client.editor_action(
                    crate::client::intents::EditorAction::AddSubscriptionNodeFile,
                ));
            }
            KeyCode::Char('X') if self.proxies.subview == ProxiesSubview::Sources => {
                return Some(
                    self.client
                        .editor_action(crate::client::intents::EditorAction::DetachNodeFile),
                );
            }
            KeyCode::Char('U') => {
                return Some(self.active_operation(Operation::UpdateSubscriptions));
            }
            KeyCode::Char('s') => {
                self.client.cycle_proxy_sort();
                return Some(Input::Idle);
            }
            KeyCode::Char('E') => {
                self.client.open_chain_editor();
                return Some(Input::Idle);
            }
            KeyCode::Char('t') => return Some(self.client.test_selected_proxy_node()),
            KeyCode::Char('T') => return Some(self.client.test_selected_group_with_progress()),
            _ => {}
        }

        let Some(snapshot) = self.live().cloned() else {
            return None;
        };
        let groups_len = snapshot.groups.len();
        if groups_len == 0 {
            return None;
        }
        self.live_state.group_selection = self.live_state.group_selection.min(groups_len - 1);
        let group = &snapshot.groups[self.live_state.group_selection];
        let members = self.proxies.sorted_members(group);

        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if self.client.pane_focus == PaneFocus::Left {
                    self.live_state.group_selection =
                        self.live_state.group_selection.saturating_sub(1);
                    self.proxies.member_selection = 0;
                } else {
                    self.proxies.member_selection = self.proxies.member_selection.saturating_sub(1);
                }
                Some(Input::Idle)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.client.pane_focus == PaneFocus::Left {
                    self.live_state.group_selection =
                        (self.live_state.group_selection + 1).min(groups_len - 1);
                    self.proxies.member_selection = 0;
                } else if !members.is_empty() {
                    self.proxies.member_selection =
                        (self.proxies.member_selection + 1).min(members.len() - 1);
                }
                Some(Input::Idle)
            }
            KeyCode::PageUp => {
                let step = 10usize;
                if self.client.pane_focus == PaneFocus::Left {
                    self.live_state.group_selection =
                        self.live_state.group_selection.saturating_sub(step);
                    self.proxies.member_selection = 0;
                } else {
                    self.proxies.member_selection =
                        self.proxies.member_selection.saturating_sub(step);
                }
                Some(Input::Idle)
            }
            KeyCode::PageDown => {
                let step = 10usize;
                if self.client.pane_focus == PaneFocus::Left {
                    self.live_state.group_selection =
                        (self.live_state.group_selection + step).min(groups_len - 1);
                    self.proxies.member_selection = 0;
                } else if !members.is_empty() {
                    self.proxies.member_selection =
                        (self.proxies.member_selection + step).min(members.len() - 1);
                }
                Some(Input::Idle)
            }
            KeyCode::Home => {
                if self.client.pane_focus == PaneFocus::Left {
                    self.live_state.group_selection = 0;
                    self.proxies.member_selection = 0;
                } else {
                    self.proxies.member_selection = 0;
                }
                Some(Input::Idle)
            }
            KeyCode::End | KeyCode::Char('G') => {
                if self.client.pane_focus == PaneFocus::Left {
                    self.live_state.group_selection = groups_len - 1;
                    self.proxies.member_selection = 0;
                } else if !members.is_empty() {
                    self.proxies.member_selection = members.len() - 1;
                }
                Some(Input::Idle)
            }
            KeyCode::Char(' ') => {
                if self.client.pane_focus == PaneFocus::Right {
                    if self.proxies.auto_select_enabled {
                        self.proxies.auto_select_enabled = false;
                        Some(Input::Idle)
                    } else {
                        Some(self.client.select_fastest_in_selected_group())
                    }
                } else {
                    Some(Input::Idle)
                }
            }
            KeyCode::Enter => {
                if self.client.pane_focus == PaneFocus::Left {
                    self.client.pane_focus = PaneFocus::Right;
                    self.proxies.member_selection = 0;
                    Some(Input::Idle)
                } else if let Some(member) = members.get(self.proxies.member_selection) {
                    let group_name = group.name.clone();
                    let member_name = member.name.clone();
                    Some(self.client.select_proxy_member(&group_name, &member_name))
                } else {
                    Some(Input::Idle)
                }
            }
            KeyCode::Esc if !self.proxies.filter.is_empty() => {
                self.proxies.filter.clear();
                self.proxies.member_selection = 0;
                Some(Input::Idle)
            }
            _ => None,
        }
    }

    pub(super) fn render_proxies(&self, f: &mut Frame<'_>, area: Rect) {
        if area.width < 4 || area.height < 3 {
            return;
        }
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);
        let is_nodes = self.proxies.subview == ProxiesSubview::NodeSelect;
        let source_count = self.node_sources.len();
        let current_outbound = self
            .selected_proxy_group()
            .map(|g| {
                format!(
                    "{} → {}",
                    g.name,
                    g.selected.as_deref().unwrap_or("—")
                )
            })
            .unwrap_or_else(|| "—".into());
        let top_line = Line::from(vec![
            Span::raw(" "),
            Span::styled(
                if is_nodes {
                    "[● 节点选择]"
                } else {
                    " ○ 节点选择 "
                },
                crate::kit::theme::chip(is_nodes, false),
            ),
            Span::styled(" │ ", crate::kit::theme::separator()),
            Span::styled(
                if !is_nodes {
                    format!("[● 订阅源管理({source_count})]")
                } else {
                    format!(" ○ 订阅源管理({source_count}) ")
                },
                crate::kit::theme::chip(!is_nodes, false),
            ),
            Span::styled(
                format!("  当前出站: {current_outbound}   排序:[{}▾]  ", self.proxies.sort.label()),
                Style::default().fg(MUTED),
            ),
            Span::styled("[U]更新全部订阅", crate::kit::theme::key()),
        ]);
        f.render_widget(Paragraph::new(top_line), rows[0]);

        if !is_nodes {
            self.render_nodes(f, rows[1]);
            return;
        }

        let Some(snapshot) = self.live() else {
            let block = self.pane_card("策略组 (Proxy Groups)", true);
            let inner = block.inner(rows[1]);
            f.render_widget(block, rows[1]);
            let msg = if self.active_core().is_some_and(|r| r.pid.is_some()) {
                "正在等待运行时策略组数据…"
            } else {
                "尚未连接 · 按 1 返回概览并按 c 连接"
            };
            crate::kit::widgets::empty_state(f, inner, msg, None);
            return;
        };

        let (left_area, right_area, _) = crate::kit::layout::split_dual_pane(
            rows[1],
            self.client.pane_focus == PaneFocus::Left,
        );

        if let Some(left) = left_area {
            let block = self.pane_card("策略组 (Proxy Groups)", true);
            let inner = block.inner(left);
            f.render_widget(block, left);
            let items: Vec<ListItem> = snapshot
                .groups
                .iter()
                .map(|g| {
                    let kind = if g.mode == "select" {
                        "手动"
                    } else if g.mode == "url-test" {
                        "自动"
                    } else if g.mode == "fallback" {
                        "容灾"
                    } else if g.mode == "load-balance" {
                        "均衡"
                    } else {
                        &g.mode
                    };
                    let sel = g.selected.as_deref().unwrap_or("—");
                    let warn = g
                        .members
                        .iter()
                        .find(|m| Some(&m.name) == g.selected.as_ref())
                        .is_some_and(|m| m.alive == Some(false));
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            format!(" {} ", crate::kit::text::pad_cells(&crate::kit::text::fit_column(&g.name, 12), 12)),
                            Style::default().add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(format!("{kind:<4} "), Style::default().fg(MUTED)),
                        Span::styled(
                            sel.to_owned(),
                            Style::default().fg(if warn { Color::Yellow } else { BLUE }),
                        ),
                        if warn {
                            Span::styled(" !", Style::default().fg(Color::Red))
                        } else {
                            Span::raw("")
                        },
                    ]))
                })
                .collect();
            let mut state = ListState::default().with_selected(
                (!items.is_empty()).then_some(
                    self.live_state
                        .group_selection
                        .min(items.len().saturating_sub(1)),
                ),
            );
            f.render_stateful_widget(
                List::new(items)
                    .highlight_style(crate::theme::selected())
                    .highlight_symbol("▸"),
                inner,
                &mut state,
            );
        }

        if let Some(right) = right_area {
            let group = snapshot.groups.get(self.live_state.group_selection);
            let title = if let Some(g) = group {
                if self.proxies.filtering || !self.proxies.filter.is_empty() {
                    format!("{} · 节点列表 (/{})", g.name, self.proxies.filter)
                } else {
                    format!("{} · 节点列表 (/ 搜索过滤)", g.name)
                }
            } else {
                "节点列表".to_owned()
            };
            let block = self.pane_card(&title, false);
            let inner = block.inner(right);
            f.render_widget(block, right);
            let Some(group) = group else {
                return;
            };
            if inner.width < 6 || inner.height < 5 {
                return;
            }

            let parts = Layout::vertical([
                Constraint::Length(2), // Auto-Select + separator
                Constraint::Min(1),    // Members list
                Constraint::Length(4), // Chain preview + QUIC constraint + hints
            ])
            .split(inner);

            // Top Auto-Select checkbox + optional progress
            let auto_line = if let Some(prog) = &self.proxies.test_progress {
                if prog.active && prog.group == group.name {
                    Line::from(vec![
                        Span::styled(
                            format!(" {} 测速中: ", self.spinner()),
                            Style::default().fg(Tone::Warning.color()),
                        ),
                        Span::raw(format!(
                            "{}/{} {}",
                            prog.current.unwrap_or(0),
                            prog.total.unwrap_or(0),
                            prog.detail
                        )),
                    ])
                } else {
                    Line::from(vec![
                        Span::styled(
                            if self.proxies.auto_select_enabled {
                                " [x] "
                            } else {
                                " [ ] "
                            },
                            Style::default().fg(Color::Cyan),
                        ),
                        Span::raw("自动选择最低延迟节点 (Auto-Select)"),
                    ])
                }
            } else {
                Line::from(vec![
                    Span::styled(
                        if self.proxies.auto_select_enabled {
                            " [x] "
                        } else {
                            " [ ] "
                        },
                        Style::default().fg(Color::Cyan),
                    ),
                    Span::raw("自动选择最低延迟节点 (Auto-Select)"),
                ])
            };
            let header_lines = vec![
                auto_line,
                Line::styled(
                    format!(" {}", "─".repeat(parts[0].width.saturating_sub(2) as usize)),
                    crate::kit::theme::separator(),
                ),
            ];
            f.render_widget(Paragraph::new(header_lines), parts[0]);

            // Members list
            let members = self.proxies.sorted_members(group);
            let items: Vec<ListItem> = members
                .iter()
                .map(|m| {
                    let is_current = group.selected.as_deref() == Some(&m.name);
                    let (glyph, glyph_color) = if m.alive == Some(false) {
                        ("✕", Color::Red)
                    } else if m.delay_ms.is_some() {
                        if m.delay_ms.is_some_and(|ms| ms < 60) {
                            ("★", Color::Green)
                        } else {
                            ("●", Color::Cyan)
                        }
                    } else {
                        ("?", MUTED)
                    };
                    let delay_text = match (m.alive, m.delay_ms) {
                        (Some(false), _) => Span::styled("连接不可达", Style::default().fg(Color::Red)),
                        (_, Some(ms)) => live::delay_span(Some(ms), m.alive),
                        _ => Span::styled("未测速", Style::default().fg(MUTED)),
                    };
                    let bar = match (m.alive, m.delay_ms) {
                        (Some(false), _) | (_, None) => Span::raw(""),
                        (_, Some(ms)) => {
                            let score = (400u64.saturating_sub(ms.min(400))) as usize;
                            crate::kit::widgets::meter(score, 0, 400, 10)
                        }
                    };
                    let name_w = (parts[1].width as usize).saturating_sub(34).clamp(8, 22);
                    ListItem::new(Line::from(vec![
                        Span::styled(format!(" {glyph} "), Style::default().fg(glyph_color)),
                        Span::styled(
                            crate::kit::text::fit_column(&m.name, name_w),
                            if is_current {
                                Style::default().fg(BLUE).add_modifier(Modifier::BOLD)
                            } else {
                                Style::default()
                            },
                        ),
                        Span::raw("  "),
                        delay_text,
                        Span::raw("  "),
                        bar,
                        if is_current {
                            Span::styled("  ◀ 当前", Style::default().fg(Color::Green))
                        } else {
                            Span::raw("")
                        },
                    ]))
                })
                .collect();

            if items.is_empty() {
                crate::kit::widgets::empty_state(
                    f,
                    parts[1],
                    "无匹配节点",
                    Some("Esc 清空过滤"),
                );
            } else {
                let mut state = ListState::default().with_selected(Some(
                    self.proxies.member_selection.min(items.len() - 1),
                ));
                f.render_stateful_widget(
                    List::new(items)
                        .highlight_style(crate::theme::selected_keep_colors())
                        .highlight_symbol("▸"),
                    parts[1],
                    &mut state,
                );
            }

            // Bottom chain preview + QUIC constraint + hints
            let chain_preview = self
                .runtime
                .telemetry
                .as_ref()
                .and_then(|t| t.chains.as_ref())
                .and_then(|chains| chains.previews.get(&group.name))
                .map(|path| {
                    if path.hops.is_empty() {
                        format!("本机 ➔ {}", group.selected.as_deref().unwrap_or(&group.name))
                    } else {
                        let hops = path
                            .hops
                            .iter()
                            .map(|h| {
                                if h.protocol.is_empty() {
                                    h.name.clone()
                                } else {
                                    format!("{} ({})", h.name, h.protocol)
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(" ➔ ");
                        format!("本机 ➔ {hops}")
                    }
                })
                .unwrap_or_else(|| {
                    format!("本机 ➔ {}", group.selected.as_deref().unwrap_or("—"))
                });
            let footer_lines = vec![
                Line::styled(
                    format!(" {}", "─".repeat(parts[2].width.saturating_sub(2) as usize)),
                    crate::kit::theme::separator(),
                ),
                Line::from(vec![
                    Span::styled(" 链式代理路径预览: ", crate::kit::theme::label()),
                    Span::styled(chain_preview, Style::default().fg(Color::Cyan)),
                ]),
                Line::styled(
                    " (协议约束: 基于 QUIC 的节点仅允许作为第 1 跳)",
                    Style::default().fg(MUTED),
                ),
                Line::from(crate::theme::key_hints(
                    " Enter 切换至此节点 · E 编辑链式跳点顺序",
                )),
            ];
            f.render_widget(Paragraph::new(footer_lines), parts[2]);
        }
    }

    pub(super) fn key_chain_editor_layer(&mut self, key: event::KeyEvent) -> Handled {
        if !self.proxies.chain_editor.open {
            return Handled::Pass;
        }
        let len = self.proxies.chain_editor.hops.len();
        match key.code {
            KeyCode::Esc => {
                self.proxies.chain_editor.close();
                return Handled::Consumed(Input::Idle);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.proxies.chain_editor.selected_hop =
                    self.proxies.chain_editor.selected_hop.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') if len > 0 => {
                self.proxies.chain_editor.selected_hop =
                    (self.proxies.chain_editor.selected_hop + 1).min(len - 1);
            }
            KeyCode::Char('K') => {
                self.proxies.chain_editor.move_up();
            }
            KeyCode::Char('J') => {
                self.proxies.chain_editor.move_down();
            }
            KeyCode::Enter => {
                return Handled::Consumed(self.client.apply_chain_editor());
            }
            _ => {}
        }
        Handled::Consumed(Input::Idle)
    }

    pub(super) fn render_chain_editor(&self, f: &mut Frame<'_>) {
        if !self.proxies.chain_editor.open {
            return;
        }
        let editor = &self.proxies.chain_editor;
        let popup = crate::kit::layout::popup(
            f.area(),
            66,
            13,
            crate::kit::layout::Anchor::Center,
        );
        crate::kit::layout::clear_popup(f, popup);
        let block = crate::kit::Panel::new(format!(" 编辑链式跳点顺序 · {} ", editor.group))
            .focused(true)
            .hints(Line::from(crate::theme::key_hints(
                " ↑↓选择 · J/K调序 · Enter保存 · Esc取消 ",
            )))
            .block();
        let inner = block.inner(popup);
        f.render_widget(block, popup);
        let mut lines: Vec<Line<'static>> = vec![
            Line::styled(
                " 协议约束: 基于 QUIC (HY2/TUIC/QUIC) 的节点仅允许作为第 1 跳",
                Style::default().fg(MUTED),
            ),
            Line::raw(""),
        ];
        for (idx, (name, proto)) in editor.hops.iter().enumerate() {
            let selected = idx == editor.selected_hop;
            let proto_label = if proto.is_empty() {
                String::new()
            } else {
                format!(" ({proto})")
            };
            lines.push(Line::styled(
                format!(
                    " {} 第 {} 跳: {name}{proto_label}",
                    if selected { "▸" } else { " " },
                    idx + 1
                ),
                if selected {
                    crate::theme::selected()
                } else {
                    Style::default()
                },
            ));
        }
        if let Some(err) = &editor.validation_error {
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                format!(" ✕ {err}"),
                Style::default().fg(Tone::Danger.color()),
            ));
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    }
}
