//! Page 1: `Overview` — Status hero + customizable responsive card grid (DESIGN.md §1.3 & §5.1).
use super::super::shell::*;
use super::super::*;
use super::draw_vdivider;
use crate::client::layout::{ModuleId, PageId};
use crate::kit::badge::{
    format_bytes, format_count, format_duration, format_latency, format_rate, latency_span,
    status_dot,
};
use crate::kit::card::{Card, MetricCard};
use crate::kit::chart::{render_dual_traffic, render_sparkline};
use crate::kit::layout::Width;
use crate::kit::state::render_empty;
use crate::kit::table::{render_table, Align, CellVal, Column, TableOptions};
use crate::kit::text;
use crate::kit::theme::key_hints;
use crate::kit::tokens::{self, Role};
use astra_model::runtime::Mode;
use ratatui::{
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use std::collections::HashMap;

impl Ui {
    pub(super) fn key_page_overview(&mut self, key: event::KeyEvent) -> Input {
        if !key.modifiers.is_empty() {
            return Input::Idle;
        }
        let group_count = self.live().map_or(0, |s| s.groups.len());
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.overview_cursor = self.overview_cursor.saturating_sub(1);
                Input::Idle
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if group_count > 0 {
                    self.overview_cursor = (self.overview_cursor + 1).min(group_count - 1);
                }
                Input::Idle
            }
            KeyCode::Home => {
                self.overview_cursor = 0;
                Input::Idle
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.overview_cursor = group_count.saturating_sub(1);
                Input::Idle
            }
            KeyCode::Char(' ') => self.client.toggle_inbound_system_proxy(),
            KeyCode::Enter => {
                if group_count > 0 {
                    self.live_state.group_selection = self.overview_cursor.min(group_count - 1);
                    self.proxies.subview = crate::client::proxies::ProxiesSubview::Groups;
                    self.navigate_top_page_ui(PageId::Proxies)
                } else {
                    self.navigate_top_page_ui(PageId::Logs)
                }
            }
            KeyCode::Char('e') if !self.is_direct_core() => {
                self.active_operation(Operation::Edit)
            }
            KeyCode::Char('r') if !self.is_direct_core() => {
                self.active_operation(Operation::Reload)
            }
            KeyCode::Char('U') if !self.is_direct_core() => {
                self.active_operation(Operation::UpdateSubscriptions)
            }
            _ => Input::Idle,
        }
    }

    pub(super) fn render_page_overview(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let bp = Width::of(area.width);
        let comfy = pal.density.is_comfortable();
        let hero_h = if comfy { 5u16 } else { 4u16 }.min(area.height);

        self.render_overview_hero(f, Rect::new(area.x, area.y, area.width, hero_h), bp);

        let body = Rect::new(
            area.x,
            area.y + hero_h,
            area.width,
            area.height.saturating_sub(hero_h),
        );
        if body.height < 3 {
            return;
        }

        let short_h = area.height < 22;
        let visible: Vec<ModuleId> = self
            .preferences
            .layout
            .visible_modules(PageId::Overview)
            .into_iter()
            .filter(|&m| m != ModuleId::Status && !(short_h && m == ModuleId::Events))
            .collect();
        if visible.is_empty() {
            return;
        }

        let ncol: usize = match bp {
            Width::Narrow => 1,
            Width::Medium => 2,
            Width::Wide => 3,
        };
        let mut cols: Vec<Vec<ModuleId>> = vec![Vec::new(); ncol];
        for module in visible {
            let target = match module {
                ModuleId::Traffic | ModuleId::Kpis | ModuleId::Monitor => 0,
                ModuleId::Groups => usize::from(ncol >= 2),
                ModuleId::TopHosts | ModuleId::Events | ModuleId::Listeners => {
                    if ncol == 3 {
                        2
                    } else if ncol == 2 {
                        1
                    } else {
                        0
                    }
                }
                _ => 0,
            };
            cols[target.min(ncol - 1)].push(module);
        }

        let col_gap = u16::from(!comfy);
        let total_gaps = col_gap.saturating_mul(ncol.saturating_sub(1) as u16);
        let base_w = body.width.saturating_sub(total_gaps) / ncol as u16;

        let mut x = body.x;
        for (ci, list) in cols.iter().enumerate() {
            let w = if ci + 1 == ncol {
                body.right().saturating_sub(x)
            } else {
                base_w
            };
            if !list.is_empty() && w >= 12 {
                self.render_overview_column(f, Rect::new(x, body.y, w, body.height), list);
            }
            if !comfy && ci + 1 < ncol {
                draw_vdivider(f, body, Some(x + w));
            }
            x = x.saturating_add(w + col_gap);
        }
    }

    fn render_overview_hero(&self, f: &mut Frame<'_>, area: Rect, bp: Width) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let active = self.active_core();
        let snap = self.live();
        let title = if self.is_direct_core() {
            "DIRECT"
        } else {
            active.map_or("—", |r| r.instance.name.as_str())
        };
        let kind_tag = if self.is_direct_core() {
            t("Direct Core")
        } else {
            t("Core")
        };
        let layout = Card::new(title)
            .right(vec![Span::styled(
                format!("{kind_tag} "),
                pal.fg(Role::TextFaint),
            )])
            .render(f, area);
        let r = layout.inner;
        if r.width < 10 || r.height == 0 {
            return;
        }
        let x0 = r.x + 1;
        let w = r.width.saturating_sub(2);

        // Row 0: state + uptime + PID (left) | Mode segmented control (right)
        let state_str = if self.is_direct_core() {
            "Running"
        } else {
            active.map_or("Stopped", |row| row.state.as_str())
        };
        let (dot, dot_role) = status_dot(state_str);
        let mut left_spans = vec![
            Span::styled(
                format!("{dot} {}  ", state_label(state_str)),
                pal.fg(dot_role).add_modifier(Modifier::BOLD),
            ),
        ];
        if let Some(row) = active {
            if row.pid.is_some() {
                left_spans.push(Span::styled(
                    format!("{}  ", format_duration(row.uptime)),
                    pal.fg(Role::TextFaint),
                ));
                if bp == Width::Wide {
                    if let Some(pid) = row.pid {
                        left_spans.push(Span::styled(format!("pid {pid}"), pal.fg(Role::TextFaint)));
                    }
                }
            }
        }
        let left_line = Line::from(left_spans);
        let lw = left_line.width() as u16;
        f.render_widget(Paragraph::new(left_line), Rect::new(x0, r.y, lw.min(w), 1));

        let modes = [Mode::Rule, Mode::Global, Mode::Direct];
        let cur_mode = snap.map(|s| s.mode);
        let mode_total_w: u16 = modes
            .iter()
            .map(|&m| text::width(mode_label(m)) as u16 + 2)
            .sum::<u16>()
            + 2;
        if w > lw + mode_total_w + 2 {
            let mut mx = r.right().saturating_sub(mode_total_w + 1);
            let sel_st = pal
                .style(Role::OnAccent, Role::AccentBg)
                .add_modifier(Modifier::BOLD);
            for (i, mode) in modes.into_iter().enumerate() {
                let lbl = format!(" {} ", mode_label(mode));
                let mw = text::width(&lbl) as u16;
                let rect = Rect::new(mx, r.y, mw, 1);
                let is_act = cur_mode == Some(mode);
                f.render_widget(
                    Paragraph::new(Span::styled(
                        lbl,
                        if is_act {
                            sel_st
                        } else {
                            pal.fg(Role::TextMuted)
                        },
                    )),
                    rect,
                );
                self.hit(rect, Target::OverviewMode(mode));
                mx += mw;
                if i < 2 {
                    f.render_widget(
                        Paragraph::new(Span::styled(g.vbar, pal.fg(Role::Line))),
                        Rect::new(mx, r.y, 1, 1),
                    );
                    mx += 1;
                }
            }
        }

        // Row 1: Takeover toggles (SYS / TUN / LAN) + optional stopped hint
        if r.height >= 2 {
            let y1 = r.y + 1;
            let toggles = [
                (0u8, snap.is_some_and(|s| s.system_proxy), t("System proxy")),
                (1u8, snap.is_some_and(|s| s.tun), "TUN"),
                (2u8, snap.is_some_and(|s| s.allow_lan), t("Allow LAN")),
            ];
            let mut tx = x0;
            for (idx, on, lbl) in toggles {
                let txt = format!("{} {lbl}", if on { g.radio_on } else { g.radio_off });
                let tw = text::width(&txt) as u16;
                if tx + tw > r.right() {
                    break;
                }
                let rect = Rect::new(tx, y1, tw, 1);
                f.render_widget(
                    Paragraph::new(Span::styled(
                        txt,
                        if on {
                            pal.fg(Role::Accent).add_modifier(Modifier::BOLD)
                        } else {
                            pal.fg(Role::TextMuted)
                        },
                    )),
                    rect,
                );
                self.hit(rect, Target::OverviewToggle(idx));
                tx = tx.saturating_add(tw + 3);
            }
            if snap.is_none() {
                let start_hint = Line::from(key_hints(&format!("s {}", t("Start"))));
                let hw = start_hint.width() as u16;
                if r.right().saturating_sub(hw + 1) > tx {
                    f.render_widget(
                        Paragraph::new(start_hint),
                        Rect::new(r.right().saturating_sub(hw + 1), y1, hw, 1),
                    );
                }
            }
        }

        // Row 2: Exit chain + latency + Exit IP (when live)
        if r.height >= 3 {
            let y2 = r.y + 2;
            if let Some(snapshot) = snap {
                let (chain, delay, alive) = crate::client::live::exit_chain(snapshot);
                let spans = vec![
                    Span::styled(format!("{} ", t("Exit")), pal.fg(Role::TextMuted)),
                    Span::styled(chain.join(&format!(" {} ", g.chevron_r)), pal.fg(Role::Text)),
                    Span::raw("  "),
                    latency_span(delay, alive == Some(false), false, ""),
                ];
                let exit_ip: Option<String> = self
                    .runtime
                    .dual_exit
                    .as_ref()
                    .and_then(|d| d.proxy.as_ref())
                    .and_then(|p| {
                        p.ip.as_deref().map(|ip| {
                            let cc = p
                                .country
                                .as_deref()
                                .or(p.region.as_deref())
                                .filter(|s| !s.is_empty())
                                .map(|r| format!(" ({r})"))
                                .unwrap_or_default();
                            format!("{} {ip}{cc}", t("Exit IP"))
                        })
                    });
                let ip_w = exit_ip
                    .as_deref()
                    .map_or(0, |s| text::width(s) as u16 + 2);
                let chain_w = w.saturating_sub(if bp != Width::Narrow { ip_w } else { 0 });
                f.render_widget(
                    Paragraph::new(Line::from(spans)),
                    Rect::new(x0, y2, chain_w, 1),
                );
                if bp != Width::Narrow {
                    if let Some(ip_str) = exit_ip {
                        let iw = text::width(&ip_str) as u16;
                        if iw < w {
                            f.render_widget(
                                Paragraph::new(Span::styled(ip_str, pal.fg(Role::TextFaint))),
                                Rect::new(r.right().saturating_sub(iw + 1), y2, iw, 1),
                            );
                        }
                    }
                }
            } else {
                f.render_widget(
                    Paragraph::new(Span::styled(
                        t("Start the core to see live data"),
                        pal.fg(Role::TextFaint),
                    )),
                    Rect::new(x0, y2, w, 1),
                );
            }
        }
    }

    fn render_overview_column(&self, f: &mut Frame<'_>, area: Rect, cards: &[ModuleId]) {
        let comfy = tokens::is_comfortable();
        let min_h = |m: ModuleId| -> u16 {
            match m {
                ModuleId::Traffic => 5,
                ModuleId::Kpis => if comfy { 7 } else { 6 },
                _ => 4,
            }
        };
        let pref_h = |m: ModuleId| -> u16 {
            match m {
                ModuleId::Traffic => 10,
                ModuleId::Kpis => if comfy { 7 } else { 6 },
                ModuleId::Groups => self
                    .live()
                    .map_or(5, |s| (s.groups.len() as u16 + if comfy { 3 } else { 2 }).clamp(5, 14)),
                ModuleId::TopHosts => if comfy { 8 } else { 7 },
                ModuleId::Events => if comfy { 8 } else { 7 },
                ModuleId::Monitor => if comfy { 6 } else { 5 },
                ModuleId::Listeners => if comfy { 7 } else { 6 },
                _ => 5,
            }
        };

        let mut avail = area.height;
        let mut shown = Vec::new();
        for &m in cards {
            let mh = min_h(m);
            if avail >= mh {
                shown.push(m);
                avail -= mh;
            }
        }
        if shown.is_empty() {
            return;
        }
        let mut heights: Vec<u16> = shown.iter().map(|&m| min_h(m)).collect();
        let mut rem = area.height.saturating_sub(heights.iter().copied().sum());
        for (i, &m) in shown.iter().enumerate() {
            let want = pref_h(m).saturating_sub(heights[i]);
            let add = rem.min(want);
            heights[i] += add;
            rem -= add;
        }
        if rem > 0 {
            let grow_idx = [
                ModuleId::Traffic,
                ModuleId::Groups,
                ModuleId::Events,
                ModuleId::TopHosts,
                ModuleId::Monitor,
                ModuleId::Listeners,
                ModuleId::Kpis,
            ]
            .iter()
            .find_map(|target| shown.iter().position(|m| m == target))
            .unwrap_or(0);
            heights[grow_idx] += rem;
        }

        let mut y = area.y;
        for (m, h) in shown.into_iter().zip(heights) {
            let rect = Rect::new(area.x, y, area.width, h);
            match m {
                ModuleId::Traffic => self.render_ov_traffic(f, rect),
                ModuleId::Kpis => self.render_ov_kpis(f, rect),
                ModuleId::Groups => self.render_ov_groups(f, rect),
                ModuleId::TopHosts => self.render_ov_top_hosts(f, rect),
                ModuleId::Events => self.render_ov_events(f, rect),
                ModuleId::Monitor => self.render_ov_monitor(f, rect),
                ModuleId::Listeners => self.render_ov_listeners(f, rect),
                _ => {}
            }
            y += h;
        }
    }

    fn render_ov_traffic(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let snap = self.live();
        let right = if snap.is_some() {
            vec![
                Span::styled(
                    format!("{} {} ", g.up, format_rate(self.runtime.rates[0], true)),
                    pal.fg(Role::Upload).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{} {} ", g.down, format_rate(self.runtime.rates[1], true)),
                    pal.fg(Role::Download).add_modifier(Modifier::BOLD),
                ),
            ]
        } else {
            Vec::new()
        };
        let r = Card::new(t("Traffic")).right(right).render(f, area).inner;
        if r.width < 4 || r.height == 0 {
            return;
        }
        let Some(snapshot) = snap else {
            render_empty(
                f,
                r,
                "",
                t("Start the core to see live data"),
                None,
                None,
                Role::TextFaint,
            );
            return;
        };
        let chart_h = r.height.saturating_sub(1).max(1);
        let pad_x = u16::from(pal.density.is_comfortable() && r.width > 4);
        let up_samples: Vec<u64> = self.runtime.history[0].iter().copied().collect();
        let down_samples: Vec<u64> = self.runtime.history[1].iter().copied().collect();
        render_dual_traffic(
            f,
            Rect::new(r.x + pad_x, r.y, r.width.saturating_sub(pad_x * 2), chart_h),
            &down_samples,
            &up_samples,
        );
        if r.height >= 2 {
            let line = Line::from(vec![
                Span::styled(format!("{} ", t("Session")), pal.fg(Role::TextMuted)),
                Span::styled(
                    format!("{} {}  ", g.up, format_bytes(snapshot.upload, false)),
                    pal.fg(Role::Upload),
                ),
                Span::styled(
                    format!("{} {}", g.down, format_bytes(snapshot.download, false)),
                    pal.fg(Role::Download),
                ),
                Span::styled("   60s", pal.fg(Role::TextFaint)),
            ]);
            f.render_widget(
                Paragraph::new(line),
                Rect::new(r.x + 1, r.bottom() - 1, r.width.saturating_sub(2), 1),
            );
        }
    }

    fn render_ov_kpis(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let r = Card::new(t("KPIs")).render(f, area).inner;
        if r.width < 12 || r.height < 2 {
            return;
        }
        let snap = self.live();
        let (exit_name, exit_ms, exit_alive) = snap
            .map(crate::client::live::exit_chain)
            .map(|(chain, ms, alive)| (chain.last().cloned().unwrap_or_default(), ms, alive))
            .unwrap_or_default();
        let (rss_str, cpu_str) = self
            .runtime
            .process_metrics
            .as_ref()
            .map(|pm| {
                let mem = pm
                    .rss_bytes
                    .map(|b| format_bytes(b, false))
                    .unwrap_or_else(|| g.dash.to_owned());
                let cpu = pm
                    .cpu_percent
                    .map(|c| format!("CPU {c:.1}%"))
                    .unwrap_or_default();
                (mem, cpu)
            })
            .unwrap_or_else(|| (g.dash.to_owned(), String::new()));

        let lat_val = match exit_ms {
            Some(ms) => format_latency(ms),
            None if exit_alive == Some(false) => g.fail.to_owned(),
            None => g.dash.to_owned(),
        };
        let lat_role = crate::kit::badge::LatencyTier::from_ms(
            exit_ms,
            exit_alive == Some(false),
            false,
        )
        .role();

        let cols = if r.width >= 76 && r.height < 4 { 4 } else { 2 };
        let cw = r.width / cols as u16;
        let cell_w = cw.saturating_sub(2) as usize;
        let conn_label = if cell_w < text::width(t("Active connections")) {
            t("Connections")
        } else {
            t("Active connections")
        };

        let items = [
            (
                conn_label,
                snap.map_or_else(
                    || g.dash.to_owned(),
                    |s| s.active.max(s.connections.len()).to_string(),
                ),
                snap.map_or_else(String::new, |s| {
                    format!("{} {}", format_count(s.total), t("total"))
                }),
                Role::Text,
            ),
            (
                t("Session traffic"),
                snap.map_or_else(
                    || g.dash.to_owned(),
                    |s| format_bytes(s.upload.saturating_add(s.download), false),
                ),
                snap.map_or_else(String::new, |s| {
                    format!(
                        "{}{} {}{}",
                        g.up,
                        format_bytes(s.upload, true),
                        g.down,
                        format_bytes(s.download, true)
                    )
                }),
                Role::Text,
            ),
            (
                t("Exit latency"),
                if snap.is_some() {
                    lat_val
                } else {
                    g.dash.to_owned()
                },
                if snap.is_some() {
                    text::truncate_cells(&exit_name, 14, g.ellipsis)
                } else {
                    String::new()
                },
                if snap.is_some() {
                    lat_role
                } else {
                    Role::TextFaint
                },
            ),
            (
                t("Core memory"),
                if snap.is_some() {
                    rss_str
                } else {
                    g.dash.to_owned()
                },
                if snap.is_some() { cpu_str } else { String::new() },
                Role::Text,
            ),
        ];

        for (i, (label, val, sub, val_role)) in items.into_iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let cx = r.x + 1 + (col as u16 * cw);
            let cy = r.y + (row as u16 * 3);
            if cy >= r.bottom() {
                continue;
            }
            f.render_widget(
                Paragraph::new(Span::styled(
                    text::truncate_cells(label, cell_w, g.ellipsis),
                    pal.fg(Role::TextMuted),
                )),
                Rect::new(cx, cy, cell_w as u16, 1),
            );
            if cy + 1 < r.bottom() {
                let vw = text::width(&val);
                let mut sp = vec![Span::styled(
                    text::truncate_cells(&val, cell_w, g.ellipsis),
                    pal.fg(val_role).add_modifier(Modifier::BOLD),
                )];
                if !sub.is_empty() && cell_w > vw + 2 {
                    sp.push(Span::raw("  "));
                    sp.push(Span::styled(
                        text::truncate_cells(&sub, cell_w.saturating_sub(vw + 2), g.ellipsis),
                        pal.fg(Role::TextFaint),
                    ));
                }
                f.render_widget(
                    Paragraph::new(Line::from(sp)),
                    Rect::new(cx, cy + 1, cell_w as u16, 1),
                );
            }
        }
    }

    fn render_ov_groups(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let focused = self.is_pane_focused(true);
        let r = Card::new(t("Proxy groups"))
            .focused(focused)
            .render(f, area)
            .inner;
        let Some(snap) = self.live() else {
            render_empty(
                f,
                r,
                g.dash,
                t("Start the core to see live data"),
                None,
                None,
                Role::TextFaint,
            );
            return;
        };
        let cols = vec![
            Column::flex(t("Name"), 10, 8),
            Column::fixed(t("Type"), 9).priority(3),
            Column::flex(t("Selected"), 12, 8),
            Column::fixed(t("Latency"), 9).align(Align::Right),
        ];
        let rows: Vec<Vec<CellVal>> = snap
            .groups
            .iter()
            .map(|grp| {
                let sel_name = grp.selected.as_deref().unwrap_or(g.dash);
                let sel_mem = grp.members.iter().find(|m| m.name == sel_name);
                let lat = latency_span(
                    sel_mem.and_then(|m| m.delay_ms),
                    sel_mem.is_some_and(|m| m.alive == Some(false)),
                    false,
                    self.spinner(),
                );
                vec![
                    CellVal::styled(
                        grp.name.clone(),
                        pal.fg(Role::Text).add_modifier(Modifier::BOLD),
                    ),
                    CellVal::role(grp.mode.clone(), Role::TextFaint),
                    CellVal::role(sel_name.to_owned(), Role::Accent),
                    CellVal::styled(lat.content.to_string(), lat.style),
                ]
            })
            .collect();
        let sel = (!rows.is_empty()).then_some(self.overview_cursor.min(rows.len().saturating_sub(1)));
        let rendered = render_table(
            f,
            r,
            &cols,
            &rows,
            &TableOptions {
                selected: sel,
                focused,
                show_header: r.height >= 6,
                empty_title: t("No proxy groups"),
                ..Default::default()
            },
        );
        self.hits
            .borrow_mut()
            .bind_rows(&rendered, Target::OverviewGroup);
    }

    fn render_ov_top_hosts(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let r = Card::new(t("Top hosts")).render(f, area).inner;
        let Some(snap) = self.live() else {
            render_empty(f, r, g.dash, t("No active traffic"), None, None, Role::TextFaint);
            return;
        };
        let mut agg: HashMap<&str, (u64, &str, usize)> = HashMap::new();
        for c in &snap.connections {
            let bytes = c.upload.saturating_add(c.download);
            let entry = agg
                .entry(c.host.as_str())
                .or_insert((0, c.outbound.as_str(), 0));
            entry.0 = entry.0.saturating_add(bytes);
            entry.2 += 1;
        }
        let mut sorted: Vec<(&str, u64, &str, usize)> = agg
            .into_iter()
            .map(|(h, (b, out, n))| (h, b, out, n))
            .collect();
        sorted.sort_by_key(|a| std::cmp::Reverse(a.1));
        sorted.truncate(5);

        let cols = vec![
            Column::flex(t("Host"), 14, 10).middle_truncate(),
            Column::fixed(t("Exit"), 13).priority(2),
            Column::fixed(t("Bytes"), 8).align(Align::Right),
        ];
        let rows: Vec<Vec<CellVal>> = sorted
            .into_iter()
            .map(|(host, bytes, outbound, _)| {
                vec![
                    CellVal::plain(host),
                    CellVal::role(outbound, crate::theme::exit_role(outbound)),
                    CellVal::styled(format_bytes(bytes, true), pal.fg(Role::TextMuted)),
                ]
            })
            .collect();
        render_table(
            f,
            r,
            &cols,
            &rows,
            &TableOptions {
                show_header: false,
                empty_glyph: g.dash,
                empty_title: t("No active connections"),
                ..Default::default()
            },
        );
    }

    fn render_ov_events(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let r = Card::new(t("Events")).render(f, area).inner;
        if r.width < 6 || r.height == 0 {
            return;
        }
        if self.ui_events.is_empty() {
            render_empty(
                f,
                r,
                g.dash,
                t("No recent events"),
                None,
                None,
                Role::TextFaint,
            );
            return;
        }
        for (i, ev) in self.ui_events.iter().take(r.height as usize).enumerate() {
            let (glyph, role) = match ev.level {
                UiEventLevel::Success => (g.ok, Role::Success),
                UiEventLevel::Info => ("•", Role::Info),
                UiEventLevel::Warning => (g.warn, Role::Warning),
                UiEventLevel::Danger => (g.fail, Role::Danger),
            };
            let msg_budget = r.width.saturating_sub(13) as usize;
            let line = Line::from(vec![
                Span::styled(format!("{} ", ev.timestamp), pal.fg(Role::TextFaint)),
                Span::styled(
                    format!("{glyph} "),
                    pal.fg(role).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    text::truncate_cells(&ev.message, msg_budget, g.ellipsis),
                    pal.fg(Role::Text),
                ),
            ]);
            f.render_widget(
                Paragraph::new(line),
                Rect::new(r.x + 1, r.y + i as u16, r.width.saturating_sub(2), 1),
            );
        }
    }

    fn render_ov_monitor(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let r = Card::new(t("Monitor mini")).render(f, area).inner;
        if r.width < 16 || r.height == 0 {
            return;
        }
        if self.live().is_none() {
            render_empty(f, r, g.dash, t("Stopped"), None, None, Role::TextFaint);
            return;
        }
        let lw = 14u16;
        let cpu_val = self
            .runtime
            .process_metrics
            .as_ref()
            .and_then(|p| p.cpu_percent)
            .map(|v| format!("{v:.1}%"))
            .unwrap_or_else(|| g.dash.to_owned());
        let mem_val = self
            .runtime
            .process_metrics
            .as_ref()
            .and_then(|p| p.rss_bytes)
            .map(|b| format_bytes(b, true))
            .unwrap_or_else(|| g.dash.to_owned());
        let down_samples: Vec<u64> = self.runtime.history[1].iter().copied().collect();
        let up_samples: Vec<u64> = self.runtime.history[0].iter().copied().collect();

        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("CPU ", pal.fg(Role::TextMuted)),
                Span::styled(cpu_val, pal.fg(Role::Text).add_modifier(Modifier::BOLD)),
            ])),
            Rect::new(r.x + 1, r.y, lw.min(r.width), 1),
        );
        if r.width > lw + 3 {
            render_sparkline(
                f,
                Rect::new(r.x + lw + 1, r.y, r.width.saturating_sub(lw + 2), 1),
                &down_samples,
                Role::Accent,
            );
        }
        if r.height >= 2 {
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("MEM ", pal.fg(Role::TextMuted)),
                    Span::styled(mem_val, pal.fg(Role::Text).add_modifier(Modifier::BOLD)),
                ])),
                Rect::new(r.x + 1, r.y + 1, lw.min(r.width), 1),
            );
            if r.width > lw + 3 {
                render_sparkline(
                    f,
                    Rect::new(r.x + lw + 1, r.y + 1, r.width.saturating_sub(lw + 2), 1),
                    &up_samples,
                    Role::Info,
                );
            }
        }
        let _ = MetricCard {
            label: "",
            value: String::new(),
            value_role: Role::Text,
            sub: String::new(),
            spark: None,
        };
    }

    fn render_ov_listeners(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let r = Card::new(t("Listeners")).render(f, area).inner;
        if r.width < 10 || r.height == 0 {
            return;
        }
        let mut rows: Vec<(&str, String)> = Vec::new();
        if let Some(insp) = &self.profiles.inspection {
            for (i, addr) in insp.listeners.iter().enumerate() {
                let kind = if i == 0 { "listen" } else { "extra" };
                rows.push((kind, addr.clone()));
            }
        } else if let Some(row) = self.active_core() {
            if let Some(details) = self.details.get(&row.instance.name) {
                if let Some(sock) = &details.control_socket {
                    rows.push(("control", sock.display().to_string()));
                }
            }
        }
        if rows.is_empty() {
            render_empty(f, r, g.dash, t("No listeners"), None, None, Role::TextFaint);
            return;
        }
        for (i, (k, v)) in rows.into_iter().take(r.height as usize).enumerate() {
            let line = crate::kit::badge::kv_line(
                k,
                vec![Span::styled(
                    text::truncate_middle(&v, r.width.saturating_sub(11) as usize),
                    pal.fg(Role::Text),
                )],
                9,
            );
            f.render_widget(
                Paragraph::new(line),
                Rect::new(r.x + 1, r.y + i as u16, r.width.saturating_sub(2), 1),
            );
        }
    }
}
