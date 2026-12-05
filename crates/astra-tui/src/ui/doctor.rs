//! View 5: `5:诊断 (Doctor)` — Health check findings + remediation diff + `a` A/B comparison.
use super::dashboard::MUTED;
use super::*;
use crate::client::doctor::DoctorSubview;
use crate::client::navigation::PaneFocus;
use crate::kit::theme::Tone;
use astra_ipc::management::v2::HealthSeverity;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::Modifier,
};

impl Ui {
    pub(super) fn doctor_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        let no_mod = key.modifiers.is_empty();
        if !no_mod {
            return None;
        }
        match key.code {
            KeyCode::Char('a') => {
                self.client.toggle_doctor_subview();
                Some(Input::Idle)
            }
            KeyCode::Char('r') => Some(self.client.recheck_health()),
            KeyCode::Char('d') => {
                self.doctor.detail_open = !self.doctor.detail_open;
                Some(Input::Idle)
            }
            KeyCode::Char('x') => {
                self.client.ignore_selected_finding();
                Some(Input::Idle)
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.doctor.selected = self.doctor.selected.saturating_sub(1);
                Some(Input::Idle)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let count = self.doctor.visible_items().len();
                if count > 0 {
                    self.doctor.selected = (self.doctor.selected + 1).min(count - 1);
                }
                Some(Input::Idle)
            }
            KeyCode::Enter => {
                if self.doctor.subview == DoctorSubview::ABComparison {
                    return Some(self.active_operation(Operation::NetTools));
                }
                Some(self.client.apply_selected_health_fix())
            }
            KeyCode::Char('N') => Some(self.active_operation(Operation::NetTools)),
            _ => None,
        }
    }

    pub(super) fn render_doctor(&self, f: &mut Frame<'_>, area: Rect) {
        if area.width < 4 || area.height < 3 {
            return;
        }
        let has_incomplete = self.doctor.is_incomplete();
        let rows = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(if has_incomplete { 1 } else { 0 }),
            Constraint::Min(0),
        ])
        .split(area);

        // Subview header bar
        let (ok, warn, err) = self.doctor.counts();
        let health_on = self.doctor.subview == DoctorSubview::Health;
        let subview_line = Line::from(vec![
            Span::raw(" "),
            Span::styled(
                if health_on {
                    "[● 健康检查 (Health)]"
                } else {
                    " ○ 健康检查 (Health) "
                },
                crate::kit::theme::chip(health_on, false),
            ),
            Span::styled(" │ ", crate::kit::theme::separator()),
            Span::styled(
                if !health_on {
                    "[● A/B 路径对照诊断]"
                } else {
                    " ○ A/B 路径对照诊断 [a]"
                },
                crate::kit::theme::chip(!health_on, false),
            ),
            Span::styled(
                format!("   {ok} 项正常 · {warn} 项警告 · {err} 项异常  "),
                Style::default().fg(MUTED),
            ),
            Span::styled("[r] 重检", crate::kit::theme::key()),
        ]);
        f.render_widget(Paragraph::new(subview_line), rows[0]);

        if has_incomplete {
            f.render_widget(
                Paragraph::new(Span::styled(
                    " ⚠ 检测未完整执行（部分诊断项超时），结果仅供参考 · 按 [r] 重新检测",
                    Style::default()
                        .fg(Color::Black)
                        .bg(Tone::Warning.color())
                        .add_modifier(Modifier::BOLD),
                )),
                rows[1],
            );
        }

        if self.doctor.subview == DoctorSubview::ABComparison {
            self.render_doctor_ab(f, rows[2]);
            return;
        }

        let (left_area, right_area, _) = crate::kit::layout::split_dual_pane(
            rows[2],
            self.client.pane_focus == PaneFocus::Left,
        );
        if let Some(left) = left_area {
            self.render_doctor_left(f, left);
        }
        if let Some(right) = right_area {
            self.render_doctor_right(f, right);
        }
    }

    fn render_doctor_left(&self, f: &mut Frame<'_>, area: Rect) {
        let block = self.pane_card("诊断项 (按严重级别排序)", true);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if self.doctor.loading {
            crate::kit::widgets::empty_state(
                f,
                inner,
                &format!("{} 正在执行健康检查…", self.spinner()),
                None,
            );
            return;
        }
        if let Some(err) = &self.doctor.error {
            crate::kit::widgets::empty_state(f, inner, err, Some("按 r 重新检测"));
            return;
        }
        let items = self.doctor.visible_items();
        if items.is_empty() {
            crate::kit::widgets::empty_state(f, inner, "暂无诊断项", Some("按 r 执行健康检查"));
            return;
        }
        let list_items: Vec<ListItem> = items
            .iter()
            .map(|item| {
                let (icon, color) = match item.severity {
                    HealthSeverity::Error => ("✕", Tone::Danger.color()),
                    HealthSeverity::Warn => ("⚠", Tone::Warning.color()),
                    HealthSeverity::Ok => ("✓", Tone::Success.color()),
                };
                ListItem::new(Line::from(vec![
                    Span::styled(format!(" {icon} "), Style::default().fg(color)),
                    Span::raw(item.title.clone()),
                ]))
            })
            .collect();
        let mut state =
            ListState::default().with_selected(Some(self.doctor.selected.min(items.len() - 1)));
        f.render_stateful_widget(
            List::new(list_items)
                .highlight_style(crate::theme::selected())
                .highlight_symbol("▸"),
            inner,
            &mut state,
        );
    }

    fn render_doctor_right(&self, f: &mut Frame<'_>, area: Rect) {
        let selected = self.doctor.selected_item();
        let title = selected
            .map(|i| i.title.as_str())
            .unwrap_or("诊断详情与修复建议");
        let block = self.pane_card(title, false);
        let inner = block.inner(area);
        f.render_widget(block, area);
        let Some(item) = selected else {
            crate::kit::widgets::empty_state(f, inner, "选择左侧诊断项查看详情", None);
            return;
        };
        let mut lines: Vec<Line<'static>> = Vec::new();
        lines.push(Line::styled(
            " 异常说明",
            Style::default().add_modifier(Modifier::BOLD),
        ));
        lines.push(Line::raw(format!("  {}", item.summary)));
        if let Some(explanation) = &item.explanation {
            lines.push(Line::styled(
                format!("  {explanation}"),
                Style::default().fg(MUTED),
            ));
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            " 修复方案 (Remediation)",
            Style::default().add_modifier(Modifier::BOLD),
        ));
        if let Some(fix_summary) = &item.fix_summary {
            lines.push(Line::raw(format!("  {fix_summary}")));
        } else {
            lines.push(Line::styled("  当前项无自动修复方案", Style::default().fg(MUTED)));
        }
        if let Some(diff) = &item.fix_diff {
            lines.push(Line::styled("  变更预览:", crate::kit::theme::label()));
            for diff_line in diff.lines() {
                let color = if diff_line.starts_with('+') {
                    Color::Green
                } else if diff_line.starts_with('-') {
                    Color::Red
                } else {
                    MUTED
                };
                lines.push(Line::styled(
                    format!("   {diff_line}"),
                    Style::default().fg(color),
                ));
            }
        }
        lines.push(Line::raw(""));
        if item.fix_id.is_some() {
            lines.push(Line::from(crate::theme::key_hints(
                "  Enter 应用修复并热重载 · x 忽略此项",
            )));
            lines.push(Line::styled(
                "  (应用后可随时按 Ctrl-Z 回滚至变更前配置版本)",
                Style::default().fg(MUTED),
            ));
        } else {
            lines.push(Line::from(crate::theme::key_hints("  x 忽略此项 · r 重新检测")));
        }
        if self.doctor.detail_open {
            lines.push(Line::styled(
                format!(" {}", "─".repeat(inner.width.saturating_sub(2) as usize)),
                crate::kit::theme::separator(),
            ));
            let cat = item.category.as_deref().unwrap_or("general");
            let conf = item.confidence.as_deref().unwrap_or("—");
            lines.push(Line::styled(
                format!(" 诊断详情 [d]: {} · {cat} · 置信度 {conf}", item.id),
                Style::default().fg(Color::Cyan),
            ));
        } else {
            lines.push(Line::from(crate::theme::key_hints(
                " d 展开诊断详情",
            )));
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    }

    fn render_doctor_ab(&self, f: &mut Frame<'_>, area: Rect) {
        let block = self.pane_card("A/B 路径对照诊断 (NetworkDiagnosticsBatch)", true);
        let inner = block.inner(area);
        f.render_widget(block, area);
        let lines = vec![
            Line::styled(
                " A/B 路径对照诊断支持对直连出口与代理出口执行同条件对比探测 (DNS / TCP / HTTP / Trace)。",
                Style::default().fg(MUTED),
            ),
            Line::raw(""),
            Line::from(crate::theme::key_hints(
                " Enter 打开网络工具执行 A/B 对照探测 · a 返回健康检查列表",
            )),
        ];
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    }
}
