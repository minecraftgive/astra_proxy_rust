//! Page 8: `Monitor` — Metric tiles, 60s/5m/1h charts, per-node traffic, and core internals (DESIGN.md §1.3).
use super::super::*;
use super::{draw_vdivider, split_lr};
use crate::client::monitor::MonitorRange;
use crate::kit::badge::{format_bytes, format_count, format_duration, kv_line};
use crate::kit::card::{Card, MetricCard};
use crate::kit::chart::{render_block_area_scaled, render_dual_traffic};
use crate::kit::layout::Width;
use crate::kit::table::{render_table, Align, CellVal, Column, TableOptions};
use crate::kit::text;
use crate::kit::tokens::{self, Role};
use ratatui::{
    layout::Rect,
    text::Span,
    widgets::Paragraph,
    Frame,
};

impl Ui {
    pub(super) fn key_page_monitor(&mut self, key: event::KeyEvent) -> Input {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Input::Idle;
        }
        if let Some(view) = &mut self.overlays.monitor {
            match key.code {
                KeyCode::Char(' ') | KeyCode::Char('p') => {
                    view.paused = !view.paused;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    view.scroll = view.scroll.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    view.scroll = view.scroll.saturating_add(1).min(view.max_scroll);
                }
                _ => {}
            }
        }
        Input::Idle
    }

    pub(super) fn render_page_monitor(&self, f: &mut Frame<'_>, area: Rect) {
        if self.render_live_guard(f, area) {
            return;
        }
        let pal = tokens::active();
        let g = pal.glyphs();
        let comfy = pal.density.is_comfortable();

        let snap = self.live().unwrap();
        let active = self.active_core();
        let mon = self.overlays.monitor.as_ref();
        let latest = mon.and_then(|v| v.samples.back());
        let range = mon.map_or(MonitorRange::Sec60, |v| v.range);
        let limit = range.sample_limit();

        let cpu_series: Vec<u64> = mon
            .map(|v| {
                v.samples
                    .iter()
                    .rev()
                    .take(limit)
                    .rev()
                    .map(|s| {
                        (s.snapshot.cpu_percent.unwrap_or(0.0).max(0.0) * 10.0).round() as u64
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mem_series: Vec<u64> = mon
            .map(|v| {
                v.samples
                    .iter()
                    .rev()
                    .take(limit)
                    .rev()
                    .map(|s| s.snapshot.memory_bytes.unwrap_or(0))
                    .collect()
            })
            .unwrap_or_default();
        let conn_series: Vec<u64> = mon
            .map(|v| {
                v.samples
                    .iter()
                    .rev()
                    .take(limit)
                    .rev()
                    .map(|s| s.snapshot.active_connections.unwrap_or(0) as u64)
                    .collect()
            })
            .unwrap_or_default();

        let cur_cpu = latest
            .and_then(|s| s.snapshot.cpu_percent)
            .or_else(|| self.runtime.process_metrics.as_ref().and_then(|p| p.cpu_percent));
        let cur_mem = latest
            .and_then(|s| s.snapshot.memory_bytes)
            .or_else(|| self.runtime.process_metrics.as_ref().and_then(|p| p.rss_bytes));
        let cur_vms = latest.and_then(|s| s.snapshot.virtual_memory_bytes);
        let uptime_secs = latest
            .map(|s| s.snapshot.uptime_secs)
            .or_else(|| active.map(|r| r.uptime))
            .unwrap_or(0);
        let pid_str = latest
            .and_then(|s| s.snapshot.pid)
            .or_else(|| active.and_then(|r| r.pid))
            .map(|p| format!("pid {p}"))
            .unwrap_or_default();

        // Top 4 MetricCards (1×4 >= 80, 2×2 < 80)
        let met_h: u16 = if comfy { 4 } else { 3 };
        let per_row: usize = if area.width >= 80 { 4 } else { 2 };
        let met_rows = 4_usize.div_ceil(per_row);
        let met_total_h = (met_rows as u16 * met_h).min(area.height);
        let cw = area.width / per_row as u16;

        let cpu_avg = if !cpu_series.is_empty() {
            let sum: u64 = cpu_series.iter().sum();
            format!("avg {:.1}%", (sum as f64 / cpu_series.len() as f64) / 10.0)
        } else {
            String::new()
        };

        let conn_label = if (cw as usize) < text::width(t("Active connections")) + 5 {
            t("Connections")
        } else {
            t("Active connections")
        };

        let metrics = [
            MetricCard {
                label: "CPU",
                value: cur_cpu
                    .map(|v| format!("{v:.1}%"))
                    .unwrap_or_else(|| g.dash.to_owned()),
                value_role: Role::Text,
                sub: cpu_avg,
                spark: (!cpu_series.is_empty()).then_some((&cpu_series, Role::Accent)),
            },
            MetricCard {
                label: t("Memory"),
                value: cur_mem
                    .map(|b| format_bytes(b, false))
                    .unwrap_or_else(|| g.dash.to_owned()),
                value_role: Role::Text,
                sub: cur_vms
                    .map(|b| format!("VMS {}", format_bytes(b, true)))
                    .unwrap_or_default(),
                spark: (!mem_series.is_empty()).then_some((&mem_series, Role::Info)),
            },
            MetricCard {
                label: conn_label,
                value: snap.active.max(snap.connections.len()).to_string(),
                value_role: Role::Text,
                sub: format!("{} {}", format_count(snap.total), t("total")),
                spark: (!conn_series.is_empty()).then_some((&conn_series, Role::TextMuted)),
            },
            MetricCard {
                label: t("Uptime"),
                value: format_duration(uptime_secs),
                value_role: Role::Text,
                sub: pid_str,
                spark: None,
            },
        ];

        for (i, card) in metrics.into_iter().enumerate() {
            let col = i % per_row;
            let row = i / per_row;
            let x = area.x + col as u16 * cw;
            let y = area.y + row as u16 * met_h;
            let w = if col + 1 == per_row {
                area.right().saturating_sub(x)
            } else {
                cw.saturating_sub(u16::from(!comfy))
            };
            card.render(f, Rect::new(x, y, w, met_h));
        }

        let rest = Rect::new(
            area.x,
            area.y + met_total_h,
            area.width,
            area.height.saturating_sub(met_total_h),
        );
        if rest.height < 4 {
            return;
        }

        let (left_area, right_area, div_x) = if Width::of(f.area().width) == Width::Wide && rest.width >= 80 {
            let (l, r, d) = split_lr(rest, 56, 36);
            (l, Some(r), d)
        } else {
            (rest, None, None)
        };

        // Left: Traffic dual chart + CPU/Memory charts
        let ch = left_area.height / 2;
        let range_tag = match range {
            MonitorRange::Sec60 => "[60s] 5m 1h ",
            MonitorRange::Min5 => "60s [5m] 1h ",
            MonitorRange::Hour1 => "60s 5m [1h] ",
        };
        let p1 = Card::new(t("Traffic"))
            .right(vec![Span::styled(range_tag, pal.fg(Role::TextFaint))])
            .render(f, Rect::new(left_area.x, left_area.y, left_area.width, ch))
            .inner;
        let up_samples: Vec<u64> = self.runtime.history[0].iter().copied().collect();
        let down_samples: Vec<u64> = self.runtime.history[1].iter().copied().collect();
        render_dual_traffic(f, p1, &down_samples, &up_samples);

        let p2 = Card::new(format!("CPU · {}", t("Memory")))
            .render(
                f,
                Rect::new(
                    left_area.x,
                    left_area.y + ch,
                    left_area.width,
                    left_area.height.saturating_sub(ch),
                ),
            )
            .inner;
        if p2.width >= 16 && p2.height >= 2 {
            let hh = (p2.height / 2).max(1);
            f.render_widget(
                Paragraph::new(Span::styled(
                    format!(
                        "CPU {}",
                        cur_cpu
                            .map(|v| format!("{v:.1}%"))
                            .unwrap_or_else(|| g.dash.to_owned())
                    ),
                    pal.fg(Role::Accent),
                )),
                Rect::new(p2.x + 1, p2.y, 11, 1),
            );
            let cpu_peak = cpu_series.iter().copied().max().unwrap_or(0);
            let cpu_hi = ((cpu_peak.saturating_mul(12)) / 10).max(50);
            render_block_area_scaled(
                f,
                Rect::new(p2.x + 12, p2.y, p2.width.saturating_sub(13), hh),
                &cpu_series,
                Role::Accent,
                Some((0, cpu_hi)),
            );
            f.render_widget(
                Paragraph::new(Span::styled(
                    format!(
                        "MEM {}",
                        cur_mem
                            .map(|b| format_bytes(b, true))
                            .unwrap_or_else(|| g.dash.to_owned())
                    ),
                    pal.fg(Role::Info),
                )),
                Rect::new(p2.x + 1, p2.y + hh, 11, 1),
            );
            let mem_min = mem_series.iter().copied().min().unwrap_or(0);
            let mem_max = mem_series.iter().copied().max().unwrap_or(1);
            let mem_lo = (mem_min.saturating_mul(9)) / 10;
            let mem_hi = ((mem_max.saturating_mul(11)) / 10).max(mem_lo.saturating_add(1));
            render_block_area_scaled(
                f,
                Rect::new(
                    p2.x + 12,
                    p2.y + hh,
                    p2.width.saturating_sub(13),
                    p2.height.saturating_sub(hh),
                ),
                &mem_series,
                Role::Info,
                Some((mem_lo, mem_hi)),
            );
        }

        // Right (>= 120): Per-node traffic table + Core internals KV list
        if let Some(ra) = right_area {
            let top_h = ((ra.height as u32 * 55) / 100) as u16;
            let p3 = Card::new(t("Per-node traffic"))
                .focused(self.is_pane_focused(false))
                .render(f, Rect::new(ra.x, ra.y, ra.width, top_h))
                .inner;
            let cols = vec![
                Column::flex(t("Name"), 12, 8),
                Column::fixed(t("Session"), 7).align(Align::Right),
                Column::fixed(t("Hour"), 7).align(Align::Right),
                Column::fixed(t("Day"), 7).align(Align::Right),
                Column::fixed(t("Week"), 7).priority(2).align(Align::Right),
            ];
            let node_rows: Vec<Vec<CellVal>> = self
                .runtime
                .telemetry
                .as_ref()
                .and_then(|t| t.traffic.as_ref())
                .and_then(|tr| tr.nodes.as_ref())
                .map(|nodes| {
                    let mut list: Vec<(&String, &astra_model::runtime::NodeTraffic)> =
                        nodes.iter().collect();
                    list.sort_by_key(|a| std::cmp::Reverse(a.1.session));
                    list.into_iter()
                        .map(|(name, nt)| {
                            vec![
                                CellVal::plain(name.clone()),
                                CellVal::plain(format_bytes(nt.session, true)),
                                CellVal::role(format_bytes(nt.hour, true), Role::TextMuted),
                                CellVal::role(format_bytes(nt.day, true), Role::TextMuted),
                                CellVal::role(format_bytes(nt.week, true), Role::TextMuted),
                            ]
                        })
                        .collect()
                })
                .unwrap_or_default();
            render_table(
                f,
                p3,
                &cols,
                &node_rows,
                &TableOptions {
                    empty_glyph: g.dash,
                    empty_title: t("No per-node traffic yet"),
                    ..Default::default()
                },
            );

            let p4 = Card::new(t("Core internals"))
                .render(
                    f,
                    Rect::new(ra.x, ra.y + top_h, ra.width, ra.height.saturating_sub(top_h)),
                )
                .inner;
            let mut kvs: Vec<(String, String)> = Vec::new();
            if let Some(sample) = latest {
                if let Some(internal) = &sample.snapshot.internal {
                    for m in &internal.metrics {
                        let val = if m.unit.is_empty() {
                            m.value.to_string()
                        } else {
                            format!("{} {}", m.value, m.unit)
                        };
                        kvs.push((m.name.clone(), val));
                    }
                }
            }
            if kvs.is_empty() {
                kvs.push((
                    t("Active connections").to_owned(),
                    snap.active.max(snap.connections.len()).to_string(),
                ));
                kvs.push((t("Total connections").to_owned(), format_count(snap.total)));
                kvs.push((t("Proxy groups").to_owned(), snap.groups.len().to_string()));
            }
            for (i, (k, v)) in kvs.into_iter().take(p4.height as usize).enumerate() {
                let lw = 20usize.min(p4.width.saturating_sub(8) as usize);
                let val_budget = (p4.width as usize).saturating_sub(lw + 3);
                f.render_widget(
                    Paragraph::new(kv_line(
                        &k,
                        vec![Span::styled(
                            text::truncate_cells(&v, val_budget, g.ellipsis),
                            pal.fg(Role::Text),
                        )],
                        lw,
                    )),
                    Rect::new(p4.x + 1, p4.y + i as u16, p4.width.saturating_sub(2), 1),
                );
            }
            draw_vdivider(f, rest, div_x);
        }
    }
}
