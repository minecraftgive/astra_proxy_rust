//! View 1: `1:概览 (Home)` — responsive dual-pane home overview.
use super::dashboard::{BLUE, MUTED};
use super::shell::PROXIES;
use super::*;
use crate::client::layout::{ModuleId, PageId};
use crate::client::navigation::{PaneFocus, ResponsiveLayout};
use crate::kit::theme::Tone;
use astra_model::runtime::Mode;
use ratatui::{
    layout::Rect,
    style::Modifier,
    widgets::Sparkline,
};

impl Ui {
    pub(super) fn home_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        let no_mod = key.modifiers.is_empty();
        if !no_mod {
            return None;
        }
        match key.code {
            KeyCode::Char('c') => Some(self.toggle_active()),
            KeyCode::Char('p') => Some(self.client.trigger_dual_exit_probe()),
            KeyCode::Char('m') => Some(self.client.cycle_mode()),
            KeyCode::Up | KeyCode::Char('k') => {
                if self.client.pane_focus == PaneFocus::Left {
                    self.home_cursor = self.home_cursor.saturating_sub(1);
                } else {
                    let count = self.dns_live().map_or(0, |d| d.records.len().min(6));
                    if count > 0 {
                        self.home_right_cursor = self.home_right_cursor.saturating_sub(1);
                    }
                }
                Some(Input::Idle)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.client.pane_focus == PaneFocus::Left {
                    let conn_count = self.connection_rows().len().min(5);
                    let max = 2 + conn_count;
                    self.home_cursor = (self.home_cursor + 1).min(max);
                } else {
                    let count = self.dns_live().map_or(0, |d| d.records.len().min(6));
                    if count > 0 {
                        self.home_right_cursor = (self.home_right_cursor + 1).min(count - 1);
                    }
                }
                Some(Input::Idle)
            }
            KeyCode::Char(' ') => {
                if self.client.pane_focus == PaneFocus::Left {
                    Some(match self.home_cursor {
                        0 => self.client.toggle_inbound_system_proxy(),
                        1 => self.client.toggle_inbound_tun(),
                        2 => self.client.toggle_inbound_allow_lan(),
                        _ => self.toggle_live_pause(),
                    })
                } else {
                    Some(Input::Idle)
                }
            }
            KeyCode::Enter => {
                if self.client.pane_focus == PaneFocus::Left {
                    if self.home_cursor <= 2 {
                        Some(self.navigate(PROXIES))
                    } else {
                        self.client.activity.subview =
                            crate::client::activity::ActivitySubview::Connections;
                        Some(self.navigate(shell::ACTIVITY))
                    }
                } else {
                    self.client.activity.subview = crate::client::activity::ActivitySubview::Dns;
                    Some(self.navigate(shell::ACTIVITY))
                }
            }
            KeyCode::Char('e') => Some(self.active_operation(Operation::Edit)),
            KeyCode::Char('D') => Some(self.active_operation(Operation::Diagnostics)),
            KeyCode::Char('N') => Some(self.active_operation(Operation::NetTools)),
            KeyCode::Char('r') => Some(self.active_operation(Operation::Reload)),
            KeyCode::Char('R') => Some(self.active_operation(Operation::Restart)),
            KeyCode::Char('U') => Some(self.active_operation(Operation::UpdateSubscriptions)),
            _ => None,
        }
    }

    pub(super) fn render_home(&self, f: &mut Frame<'_>, area: Rect) {
        let Some(row) = self.active_core() else {
            let block = self.pane_card("连接与路由控制", true);
            let inner = block.inner(area);
            f.render_widget(block, area);
            crate::kit::widgets::empty_state(
                f,
                inner,
                "尚未创建配置档。按 6 进入配置档页，按 n 新建，或按 : 打开命令面板。",
                None,
            );
            return;
        };
        let visible = self.preferences.layout.visible_modules(PageId::Home);
        if visible.is_empty() {
            let block = self.pane_card("概览", true);
            let inner = block.inner(area);
            f.render_widget(block, area);
            crate::kit::widgets::empty_state(
                f,
                inner,
                "当前概览页所有模块均已隐藏",
                Some("按 , 打开 Settings -> 界面布局 重新启用模块"),
            );
            return;
        }
        let show_left = visible.contains(&ModuleId::Status);
        let right_modules: Vec<ModuleId> = visible
            .into_iter()
            .filter(|&m| m != ModuleId::Status)
            .collect();
        let show_right = !right_modules.is_empty();
        if show_left && show_right {
            let (left_area, right_area, layout) = crate::kit::layout::split_dual_pane(
                area,
                self.client.pane_focus == PaneFocus::Left,
            );
            let compact = !matches!(layout, ResponsiveLayout::Wide { .. });
            if let Some(left) = left_area {
                self.render_home_left(f, left, row);
            }
            if let Some(right) = right_area {
                self.render_home_right(f, right, row, compact, &right_modules);
            }
        } else if show_left {
            self.render_home_left(f, area, row);
        } else {
            let compact = area.width < 60;
            self.render_home_right(f, area, row, compact, &right_modules);
        }
    }

    fn render_home_left(&self, f: &mut Frame<'_>, area: Rect, row: &Row) {
        let block = self.pane_card("连接与路由控制", true);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width < 4 || inner.height == 0 {
            return;
        }
        let header = self.client.header();
        let snapshot = self.live();
        let mut lines: Vec<Line<'static>> = Vec::new();

        // Connection status + exit node
        let (dot, dot_color, conn_text) = if header.connected {
            let exit = if header.exit_chain.is_empty() {
                "—".to_owned()
            } else {
                header.exit_chain.clone()
            };
            let latency = match (header.alive, header.delay_ms) {
                (Some(false), _) => " (连接不可达)".to_owned(),
                (_, Some(ms)) => format!(" ({ms} ms)"),
                _ => String::new(),
            };
            ("●", Color::Green, format!("已连接 · 出站节点 {exit}{latency}"))
        } else {
            ("○", MUTED, format!("未连接 · {}", row.instance.name))
        };
        lines.push(Line::from(vec![
            Span::styled(format!(" {dot} "), Style::default().fg(dot_color)),
            Span::styled(conn_text, Style::default().add_modifier(Modifier::BOLD)),
        ]));

        // Dual exit info (Proxy & Direct)
        let dual = self.runtime.dual_exit.as_ref();
        let proxy_exit = dual.and_then(|d| d.proxy.as_ref()).map(|ep| {
            let ip = ep.ip.as_deref().unwrap_or("—");
            let loc = [ep.city.as_deref(), ep.country.as_deref()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(", ");
            let loc = if loc.is_empty() {
                String::new()
            } else {
                format!(" ({loc})")
            };
            format!("{ip}{loc}")
        }).or_else(|| header.exit_ip.clone()).unwrap_or_else(|| "—".into());
        let direct_exit = dual.and_then(|d| d.direct.as_ref()).map(|ep| {
            let ip = ep.ip.as_deref().unwrap_or("—");
            let mut meta = Vec::new();
            if let Some(loc) = ep.city.as_deref().or(ep.country.as_deref()) {
                meta.push(loc.to_owned());
            }
            if let Some(ms) = ep.latency_ms {
                meta.push(format!("{ms}ms"));
            }
            if meta.is_empty() {
                ip.to_owned()
            } else {
                format!("{ip} ({})", meta.join(", "))
            }
        }).unwrap_or_else(|| {
            if dual.is_some_and(|d| d.probing) {
                format!("{} 探测中…", self.spinner())
            } else {
                "— (按 p 探测)".into()
            }
        });
        lines.push(Line::from(vec![
            Span::styled("   代理出口: ", crate::kit::theme::label()),
            Span::raw(proxy_exit),
        ]));
        lines.push(Line::from(vec![
            Span::styled("   直连出口: ", crate::kit::theme::label()),
            Span::raw(direct_exit),
        ]));
        lines.push(Line::raw(""));
        lines.push(Line::from(crate::theme::key_hints(
            if header.connected {
                "   c 断开连接 · p 双出口探测 · Enter 切换主节点"
            } else {
                "   c 连接 · p 双出口探测 · Enter 切换主节点"
            },
        )));
        lines.push(Line::styled(
            format!(" {}", "─".repeat(inner.width.saturating_sub(2) as usize)),
            crate::kit::theme::separator(),
        ));

        // Routing Mode [m] & Inbound Takeover [Space]
        let mode = snapshot.map(|s| s.mode);
        let takeover = snapshot
            .map(|s| (s.system_proxy, s.tun, s.allow_lan))
            .or_else(|| {
                self.details
                    .get(&row.instance.name)
                    .and_then(|d| d.inbound_takeover)
                    .map(|t| (t.system_proxy, t.tun, t.allow_lan))
            })
            .unwrap_or((false, false, false));

        let port_hint = self
            .details
            .get(&row.instance.name)
            .and_then(|d| d.listeners.first())
            .and_then(|l| l.rsplit(':').next())
            .map(|p| format!(" (:{p})"))
            .unwrap_or_default();

        lines.push(Line::from(vec![
            Span::styled(" 路由模式 ", crate::kit::theme::label()),
            Span::styled("[m]", crate::kit::theme::key()),
            Span::raw("      "),
            Span::styled("入站接管 ", crate::kit::theme::label()),
            Span::styled("[Space]", crate::kit::theme::key()),
        ]));

        let modes = [
            (Mode::Rule, "规则模式 (Rule)"),
            (Mode::Global, "全局代理 (Global)"),
            (Mode::Direct, "全局直连 (Direct)"),
        ];
        let inbounds = [
            (format!("系统代理{port_hint}"), takeover.0),
            ("TUN 模式".to_owned(), takeover.1),
            ("允许局域网连接".to_owned(), takeover.2),
        ];

        let left_focused = self.is_pane_focused(true);
        let col_w = (inner.width as usize / 2).max(16);
        for i in 0..3 {
            let (m_val, m_label) = modes[i];
            let m_on = mode == Some(m_val);
            let m_text = format!(
                " {} {}",
                if m_on { "(●)" } else { "( )" },
                m_label
            );
            let (ib_label, ib_on) = &inbounds[i];
            let focused_row = left_focused && self.home_cursor == i;
            let ib_text = format!(
                "{} {} {ib_label}",
                if focused_row { "▸" } else { " " },
                if *ib_on { "[x]" } else { "[ ]" }
            );
            let pad = col_w.saturating_sub(crate::kit::text::width(&m_text));
            lines.push(Line::from(vec![
                Span::styled(
                    m_text,
                    if m_on {
                        Style::default().fg(BLUE).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(MUTED)
                    },
                ),
                Span::raw(" ".repeat(pad.max(1))),
                Span::styled(
                    ib_text,
                    if focused_row {
                        crate::theme::selected()
                    } else if *ib_on {
                        Style::default().fg(Color::Green)
                    } else {
                        Style::default().fg(MUTED)
                    },
                ),
            ]));
        }

        lines.push(Line::styled(
            format!(" {}", "─".repeat(inner.width.saturating_sub(2) as usize)),
            crate::kit::theme::separator(),
        ));
        lines.push(Line::styled(" 近期活跃连接", crate::kit::theme::label()));

        let conns = self.connection_rows();
        if conns.is_empty() {
            lines.push(Line::styled(
                if header.connected {
                    "   暂无活跃连接"
                } else {
                    "   连接后显示近期活跃连接"
                },
                Style::default().fg(MUTED),
            ));
        } else {
            let avail_rows = inner.height.saturating_sub(lines.len() as u16) as usize;
            for (idx, conn_row) in conns.iter().take(avail_rows.max(1)).enumerate() {
                let c = &conn_row.connection;
                let proc_name = c
                    .process
                    .as_ref()
                    .map(|p| p.name.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("—");
                let focused_conn = left_focused && self.home_cursor == 3 + idx;
                let proc_s = crate::kit::text::fit_column(proc_name, 8);
                let host_w = (inner.width as usize).saturating_sub(34).max(8);
                let host_s = crate::kit::text::fit_column(&c.host, host_w);
                let out_s = crate::kit::text::fit_column(&c.outbound, 8);
                let rate_s = format!(
                    "↑{} ↓{}",
                    live::bytes(c.upload),
                    live::bytes(c.download)
                );
                lines.push(
                    Line::from(vec![
                        Span::raw(if focused_conn { "▸ " } else { "  " }),
                        Span::styled(proc_s, Style::default().fg(MUTED)),
                        Span::raw(" "),
                        Span::raw(host_s),
                        Span::raw(" "),
                        Span::styled(
                            out_s,
                            Style::default().fg(crate::theme::exit_color(&c.outbound)),
                        ),
                        Span::raw(" "),
                        Span::styled(rate_s, Style::default().fg(MUTED)),
                    ])
                    .style(if focused_conn {
                        crate::theme::selected()
                    } else {
                        Style::default()
                    }),
                );
            }
        }
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn render_home_right(
        &self,
        f: &mut Frame<'_>,
        area: Rect,
        _row: &Row,
        compact: bool,
        modules: &[ModuleId],
    ) {
        let block = self.pane_card("运行状态", false);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width < 4 || inner.height == 0 {
            return;
        }
        let snapshot = self.live();
        let pm = self.runtime.process_metrics.as_ref();
        let cpu = pm
            .and_then(|m| m.cpu_percent)
            .filter(|v| v.is_finite())
            .map(|v| format!("{v:>4.1}%"))
            .unwrap_or_else(|| "  —  ".into());
        let rss = pm
            .and_then(|m| m.rss_bytes)
            .map(live::bytes)
            .unwrap_or_else(|| "—".into());

        let up_rate = if self.runtime_rates_available() {
            format!(
                "{}/s",
                live::rate_value(Some(self.runtime.rates[0]), true).trim()
            )
        } else {
            "—/s".into()
        };
        let down_rate = if self.runtime_rates_available() {
            format!(
                "{}/s",
                live::rate_value(Some(self.runtime.rates[1]), true).trim()
            )
        } else {
            "—/s".into()
        };

        let has_traffic_chart = modules.contains(&ModuleId::TrafficChart);
        let sep_text = format!(" {}", "─".repeat(inner.width.saturating_sub(2) as usize));
        let mut y = inner.y;

        for (mod_idx, &module) in modules.iter().enumerate() {
            if y >= inner.bottom() {
                break;
            }
            if mod_idx > 0 {
                f.render_widget(
                    Paragraph::new(Span::styled(sep_text.clone(), crate::kit::theme::separator())),
                    Rect::new(inner.x, y, inner.width, 1),
                );
                y += 1;
                if y >= inner.bottom() {
                    break;
                }
            }
            match module {
                ModuleId::TrafficChart => {
                    // Row 0: ↑ rate + sparkline + CPU
                    if y < inner.bottom() {
                        let line = Rect::new(inner.x, y, inner.width, 1);
                        let left_text = format!(" ↑ {:<9}", up_rate);
                        let right_text = format!("CPU {cpu} ");
                        let lw = crate::kit::text::width(&left_text) as u16;
                        let rw = crate::kit::text::width(&right_text) as u16;
                        f.render_widget(
                            Paragraph::new(Span::styled(
                                left_text,
                                Style::default().fg(crate::kit::theme::UPLOAD),
                            )),
                            Rect::new(line.x, y, lw.min(line.width), 1),
                        );
                        if !compact && line.width > lw + rw + 6 {
                            let spark_w = (line.width - lw - rw - 2).min(24);
                            let data: Vec<u64> = self.runtime.history[0].iter().copied().collect();
                            let tail = &data[data.len().saturating_sub(spark_w as usize)..];
                            f.render_widget(
                                Sparkline::default()
                                    .data(tail)
                                    .style(Style::default().fg(crate::kit::theme::UPLOAD)),
                                Rect::new(line.x + lw + 1, y, spark_w, 1),
                            );
                        }
                        if line.width > rw {
                            f.render_widget(
                                Paragraph::new(Span::styled(
                                    right_text,
                                    crate::kit::theme::label(),
                                )),
                                Rect::new(line.right() - rw, y, rw, 1),
                            );
                        }
                        y += 1;
                    }
                    // Row 1: ↓ rate + sparkline + RAM
                    if y < inner.bottom() {
                        let line = Rect::new(inner.x, y, inner.width, 1);
                        let left_text = format!(" ↓ {:<9}", down_rate);
                        let right_text = format!("RAM {rss} ");
                        let lw = crate::kit::text::width(&left_text) as u16;
                        let rw = crate::kit::text::width(&right_text) as u16;
                        f.render_widget(
                            Paragraph::new(Span::styled(
                                left_text,
                                Style::default().fg(crate::kit::theme::DOWNLOAD),
                            )),
                            Rect::new(line.x, y, lw.min(line.width), 1),
                        );
                        if !compact && line.width > lw + rw + 6 {
                            let spark_w = (line.width - lw - rw - 2).min(24);
                            let data: Vec<u64> = self.runtime.history[1].iter().copied().collect();
                            let tail = &data[data.len().saturating_sub(spark_w as usize)..];
                            f.render_widget(
                                Sparkline::default()
                                    .data(tail)
                                    .style(Style::default().fg(crate::kit::theme::DOWNLOAD)),
                                Rect::new(line.x + lw + 1, y, spark_w, 1),
                            );
                        }
                        if line.width > rw {
                            f.render_widget(
                                Paragraph::new(Span::styled(
                                    right_text,
                                    crate::kit::theme::label(),
                                )),
                                Rect::new(line.right() - rw, y, rw, 1),
                            );
                        }
                        y += 1;
                    }
                }
                ModuleId::Kpi => {
                    let active = snapshot.map_or(0, |s| s.active);
                    let total = snapshot.map_or(0, |s| s.upload.saturating_add(s.download));
                    let mut spans = vec![
                        Span::styled(" 活跃连接: ", crate::kit::theme::label()),
                        Span::raw(format!("{active}")),
                        Span::styled(" · 累计转发: ", crate::kit::theme::label()),
                        Span::raw(live::bytes(total)),
                    ];
                    if !has_traffic_chart {
                        spans.push(Span::styled(" · CPU ", crate::kit::theme::label()));
                        spans.push(Span::raw(cpu.trim().to_owned()));
                        spans.push(Span::styled(" · RAM ", crate::kit::theme::label()));
                        spans.push(Span::raw(rss.clone()));
                    }
                    f.render_widget(
                        Paragraph::new(Line::from(spans)),
                        Rect::new(inner.x, y, inner.width, 1),
                    );
                    y += 1;
                }
                ModuleId::TopHosts => {
                    let mut host_lines: Vec<Line<'static>> = Vec::new();
                    host_lines.push(Line::styled(
                        " Top Hosts (活跃主机 Top 5)",
                        crate::kit::theme::label(),
                    ));
                    let top_hosts = self
                        .runtime
                        .telemetry
                        .as_ref()
                        .map(|t| t.top_hosts.as_slice())
                        .unwrap_or(&[]);
                    if top_hosts.is_empty() {
                        host_lines.push(Line::styled("   暂无活跃主机", Style::default().fg(MUTED)));
                    } else {
                        let host_w = (inner.width as usize).saturating_sub(30).max(10);
                        for (host, flows, up, down) in top_hosts.iter().take(5) {
                            let host_col = crate::kit::text::fit_column(host, host_w);
                            let flows_col = format!("{flows:>3} flows");
                            let bytes_col = format!("↑{} ↓{}", live::bytes(*up), live::bytes(*down));
                            host_lines.push(Line::from(vec![
                                Span::raw("  "),
                                Span::raw(host_col),
                                Span::raw(" "),
                                Span::styled(flows_col, Style::default().fg(BLUE)),
                                Span::raw(" "),
                                Span::styled(bytes_col, Style::default().fg(MUTED)),
                            ]));
                        }
                    }
                    let count = (host_lines.len() as u16).min(inner.bottom().saturating_sub(y));
                    if count > 0 {
                        f.render_widget(
                            Paragraph::new(host_lines),
                            Rect::new(inner.x, y, inner.width, count),
                        );
                        y += count;
                    }
                }
                ModuleId::Events => {
                    let mut rest_lines: Vec<Line<'static>> = Vec::new();
                    rest_lines.push(Line::styled(
                        " 最近 DNS 解析 (DNS)",
                        crate::kit::theme::label(),
                    ));
                    if let Some(dns) = self.dns_live() {
                        if dns.records.is_empty() {
                            rest_lines.push(Line::styled(
                                "   暂无 DNS 记录",
                                Style::default().fg(MUTED),
                            ));
                        } else {
                            let right_focused = self.is_pane_focused(false);
                            let domain_w = (inner.width as usize).saturating_sub(28).max(10);
                            for (idx, rec) in
                                dns.records.iter().take(if compact { 2 } else { 4 }).enumerate()
                            {
                                let selected = right_focused && idx == self.home_right_cursor;
                                let answer = rec
                                    .answers
                                    .first()
                                    .cloned()
                                    .unwrap_or_else(|| rec.status.clone());
                                let ms = format!("{:.0}ms", rec.duration_us as f64 / 1000.0);
                                let status_color = match rec.status.as_str() {
                                    "NoError" => Color::Green,
                                    "NXDomain" => Color::Yellow,
                                    _ => Color::Red,
                                };
                                rest_lines.push(
                                    Line::from(vec![
                                        Span::styled(
                                            format!(" {:<3} ", rec.query_type),
                                            Style::default().fg(MUTED),
                                        ),
                                        Span::raw(crate::kit::text::fit_column(
                                            &rec.domain,
                                            domain_w,
                                        )),
                                        Span::raw(" "),
                                        Span::styled(
                                            crate::kit::text::fit_column(&answer, 14),
                                            Style::default().fg(status_color),
                                        ),
                                        Span::styled(format!(" {ms}"), Style::default().fg(MUTED)),
                                    ])
                                    .style(if selected {
                                        crate::theme::selected()
                                    } else {
                                        Style::default()
                                    }),
                                );
                            }
                        }
                    } else {
                        rest_lines.push(Line::styled(
                            "   连接后显示 DNS 解析日志",
                            Style::default().fg(MUTED),
                        ));
                    }

                    rest_lines.push(Line::styled(
                        sep_text.clone(),
                        crate::kit::theme::separator(),
                    ));
                    rest_lines.push(Line::styled(" 状态通知", crate::kit::theme::label()));
                    let notices = self.client.notices();
                    if notices.is_empty() {
                        rest_lines.push(Line::styled(
                            "   ✓ 运行状态正常",
                            Style::default().fg(Tone::Success.color()),
                        ));
                    } else {
                        for (sev, text) in notices {
                            let tone = match sev {
                                crate::client::overview::Severity::Success => Tone::Success,
                                crate::client::overview::Severity::Warning => Tone::Warning,
                                crate::client::overview::Severity::Error => Tone::Danger,
                            };
                            rest_lines.push(Line::from(vec![
                                Span::styled(
                                    format!(" {} ", tone.icon()),
                                    Style::default().fg(tone.color()),
                                ),
                                Span::raw(text),
                            ]));
                        }
                    }
                    let remaining = inner.bottom().saturating_sub(y);
                    let count = (rest_lines.len() as u16).min(remaining);
                    if count > 0 {
                        f.render_widget(
                            Paragraph::new(rest_lines).wrap(Wrap { trim: false }),
                            Rect::new(inner.x, y, inner.width, count),
                        );
                        y += count;
                    }
                }
                ModuleId::Monitor => {
                    let mut mon_lines: Vec<Line<'static>> = Vec::new();
                    mon_lines.push(Line::styled(
                        " 系统监控 (Monitor)",
                        crate::kit::theme::label(),
                    ));
                    let seq = self
                        .runtime
                        .telemetry
                        .as_ref()
                        .map_or(0, |t| t.sample_sequence);
                    let gens = self
                        .runtime
                        .telemetry
                        .as_ref()
                        .map_or(0, |t| t.generations.len());
                    mon_lines.push(Line::from(vec![
                        Span::styled("  CPU ", crate::kit::theme::label()),
                        Span::raw(cpu.trim().to_owned()),
                        Span::styled(" · RAM ", crate::kit::theme::label()),
                        Span::raw(rss.clone()),
                        Span::styled(" · 采样 #", crate::kit::theme::label()),
                        Span::raw(format!("{seq}")),
                        Span::styled(" · 代际 ", crate::kit::theme::label()),
                        Span::raw(format!("{gens}")),
                    ]));
                    let count = (mon_lines.len() as u16).min(inner.bottom().saturating_sub(y));
                    if count > 0 {
                        f.render_widget(
                            Paragraph::new(mon_lines),
                            Rect::new(inner.x, y, inner.width, count),
                        );
                        y += count;
                    }
                }
                _ => {}
            }
        }
    }
}
