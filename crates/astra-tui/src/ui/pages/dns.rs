//! Page 4: `DNS` — Query log table + side pane/segments `Resolvers · Lookup · Fake-IP` (DESIGN.md §1.3).
use super::super::shell::*;
use super::super::*;
use super::{draw_vdivider, split_lr};
use crate::client::dns::DnsSideTab;
use crate::kit::badge::{format_latency, kv_line};
use crate::kit::card::{Card, SegmentTab};
use crate::kit::layout::Width;
use crate::kit::overlay::{render_overlay_box, sheet_rect};
use crate::kit::table::{render_table, Align, CellVal, Column, TableOptions};
use crate::kit::text;
use crate::kit::theme::key_hints;
use crate::kit::tokens::{self, Role};
use astra_model::runtime::DnsQuery;
use ratatui::{
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

const RECORD_TYPES: [&str; 6] = ["A", "AAAA", "CNAME", "TXT", "MX", "HTTPS"];

impl Ui {
    pub(super) fn key_page_dns(&mut self, key: event::KeyEvent) -> Input {
        if self.dns_state.filtering {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => self.dns_state.filtering = false,
                KeyCode::Backspace => {
                    self.dns_state.filter.pop();
                    self.dns_state.selected = None;
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.dns_state.filter.clear();
                    self.dns_state.selected = None;
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.dns_state.filter.push(c);
                    self.dns_state.selected = None;
                }
                _ => {}
            }
            return Input::Idle;
        }
        if self.dns_state.query_open {
            match key.code {
                KeyCode::Esc => self.dns_state.query_open = false,
                KeyCode::Tab => {
                    self.dns_state.record = (self.dns_state.record + 1) % RECORD_TYPES.len();
                }
                KeyCode::Backspace => {
                    self.dns_state.target.pop();
                }
                KeyCode::Enter => {
                    self.dns_state.query_open = false;
                    let target = self.dns_state.target.trim().to_owned();
                    if !target.is_empty() {
                        self.client.notify_info(format!(
                            "DNS {} ({})",
                            target,
                            RECORD_TYPES[self.dns_state.record % RECORD_TYPES.len()]
                        ));
                    }
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && self.dns_state.target.len() < 253 =>
                {
                    self.dns_state.target.push(c);
                }
                _ => {}
            }
            return Input::Idle;
        }
        if self.dns_state.fakeip_editing {
            match key.code {
                KeyCode::Esc => self.dns_state.fakeip_editing = false,
                KeyCode::Backspace => {
                    self.dns_state.fakeip_input.pop();
                }
                KeyCode::Enter => {
                    self.dns_state.fakeip_editing = false;
                    let ip = self.dns_state.fakeip_input.trim().to_owned();
                    let found = self.dns_rows().into_iter().find_map(|q| {
                        q.answers
                            .iter()
                            .any(|a| a == &ip)
                            .then(|| q.domain.clone())
                    });
                    self.dns_state.fakeip_result = Some(found.unwrap_or_else(|| {
                        format!("{} ({})", t("No Fake-IP mapping found"), ip)
                    }));
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && self.dns_state.fakeip_input.len() < 64 =>
                {
                    self.dns_state.fakeip_input.push(c);
                }
                _ => {}
            }
            return Input::Idle;
        }
        if key.code == KeyCode::Esc && self.dns_detail_sheet {
            self.dns_detail_sheet = false;
            return Input::Idle;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Input::Idle;
        }
        let count = self.dns_rows().len();
        let cur = self.dns_selected_index();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.client.select_dns(cur.saturating_sub(1));
                Input::Idle
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if count > 0 {
                    self.client.select_dns((cur + 1).min(count - 1));
                }
                Input::Idle
            }
            KeyCode::Home => {
                self.client.select_dns(0);
                Input::Idle
            }
            KeyCode::End | KeyCode::Char('G') => {
                if count > 0 {
                    self.client.select_dns(count - 1);
                }
                Input::Idle
            }
            KeyCode::Enter => {
                self.dns_detail_sheet = !self.dns_detail_sheet;
                Input::Idle
            }
            KeyCode::Char('q') => {
                self.dns_state.side_tab = DnsSideTab::Lookup;
                self.dns_state.query_open = true;
                Input::Idle
            }
            KeyCode::Char('i') => {
                self.dns_state.side_tab = DnsSideTab::FakeIp;
                self.dns_state.fakeip_editing = true;
                Input::Idle
            }
            _ => Input::Idle,
        }
    }

    pub(super) fn render_page_dns(&self, f: &mut Frame<'_>, area: Rect) {
        if self.render_live_guard(f, area) {
            return;
        }
        let pal = tokens::active();
        let g = pal.glyphs();
        let bp = Width::of(f.area().width);
        let show_side = bp == Width::Wide && area.width >= 80 && area.height >= 20;
        let (left_area, right_area, div_x) = if show_side {
            let (l, r, d) = split_lr(area, 64, 44);
            (l, Some(r), d)
        } else {
            (area, None, None)
        };

        let records = self.dns_rows();
        let paused = self.dns_state.frozen.is_some();
        let mut right_acc = Vec::new();
        if paused {
            right_acc.push(Span::styled(
                format!("{} ", g.paused),
                pal.fg(Role::Warning).add_modifier(Modifier::BOLD),
            ));
        }
        right_acc.push(Span::styled(
            format!("{} ", records.len()),
            pal.fg(Role::TextFaint),
        ));

        let left_focused = self.is_pane_focused(true);
        let left_card = Card::new(t("DNS"))
            .focused(left_focused)
            .right(right_acc)
            .render(f, left_area);

        let cols = vec![
            Column::fixed(t("Time"), 8).priority(2),
            Column::flex(t("Domain"), 14, 14).middle_truncate(),
            Column::fixed(t("Type"), 5).priority(2),
            Column::flex(t("Answer"), 12, 12),
            Column::fixed("F", 1),
            Column::fixed(t("Resolver"), 7).priority(3),
            Column::fixed(t("Latency"), 7).priority(3).align(Align::Right),
            Column::fixed(t("Cache"), 5).priority(4),
        ];

        let rows: Vec<Vec<CellVal>> = records
            .iter()
            .map(|q| {
                let is_fake = q.source.eq_ignore_ascii_case("fake-ip")
                    || q.source.eq_ignore_ascii_case("fakeip");
                let time_str = i64::try_from(q.timestamp_ms)
                    .ok()
                    .and_then(chrono::DateTime::from_timestamp_millis)
                    .map(|dt| dt.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
                    .unwrap_or_else(|| g.dash.to_owned());
                let answer = if let Some(first) = q.answers.first() {
                    if q.answers.len() > 1 {
                        format!("{first} +{}", q.answers.len() - 1)
                    } else {
                        first.clone()
                    }
                } else if let Some(err) = &q.error {
                    format!("{} {err}", g.fail)
                } else {
                    g.dash.to_owned()
                };
                let lat_val = if is_fake {
                    CellVal::role(g.dash, Role::TextFaint)
                } else {
                    let ms = q.duration_us / 1000;
                    let tier = crate::kit::badge::LatencyTier::from_ms(
                        Some(ms),
                        q.error.is_some(),
                        false,
                    );
                    CellVal::role(format_latency(ms), tier.role())
                };
                let transport = q
                    .upstream
                    .as_deref()
                    .map(short_transport)
                    .unwrap_or(g.dash);
                let cache_hit = if q.source.eq_ignore_ascii_case("cache") {
                    "hit"
                } else {
                    ""
                };
                vec![
                    CellVal::role(time_str, Role::TextFaint),
                    CellVal::plain(q.domain.clone()),
                    CellVal::role(q.query_type.clone(), Role::TextMuted),
                    CellVal::role(
                        answer,
                        if is_fake {
                            Role::Info
                        } else if q.error.is_some() {
                            Role::Danger
                        } else {
                            Role::Text
                        },
                    ),
                    CellVal::styled(
                        if is_fake { "F".to_owned() } else { " ".to_owned() },
                        pal.fg(Role::Info).add_modifier(Modifier::BOLD),
                    ),
                    CellVal::role(transport.to_owned(), Role::TextFaint),
                    lat_val,
                    CellVal::role(cache_hit.to_owned(), Role::TextFaint),
                ]
            })
            .collect();

        let sel = (!rows.is_empty()).then_some(self.dns_selected_index().min(rows.len().saturating_sub(1)));
        let filter_footer = (!self.dns_state.filter.is_empty())
            .then(|| format!("{} · / \"{}\"", rows.len(), self.dns_state.filter));
        let rendered = render_table(
            f,
            left_card.inner,
            &cols,
            &rows,
            &TableOptions {
                selected: sel,
                focused: left_focused,
                footer: filter_footer.as_deref(),
                empty_glyph: g.dash,
                empty_title: t("No DNS queries recorded"),
                ..Default::default()
            },
        );
        self.hits.borrow_mut().bind_rows(&rendered, Target::DnsRow);

        if let Some(side_area) = right_area {
            self.render_dns_side(f, side_area);
            draw_vdivider(f, area, div_x);
        }

        if self.dns_detail_sheet {
            let selected = sel.and_then(|i| records.get(i).copied());
            self.render_dns_detail_sheet(f, area, selected);
        }
    }

    fn render_dns_side(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let segs = [
            SegmentTab::new(t("Resolvers")),
            SegmentTab::new(t("Lookup")),
            SegmentTab::new("Fake-IP"),
        ];
        let active_idx = self.dns_state.side_tab.index();
        let card = Card::new("")
            .focused(self.is_pane_focused(false))
            .segments(&segs, active_idx)
            .render(f, area);
        for (rect, idx) in card.segment_hits {
            self.hit(rect, Target::Segment(idx));
        }
        let r = card.inner;
        if r.width < 10 || r.height < 2 {
            return;
        }
        let x = r.x + 1;
        let w = r.width.saturating_sub(2);
        let mut y = r.y;

        match self.dns_state.side_tab {
            DnsSideTab::Resolvers => {
                let dns_cfg = self.dns_resolver();
                let fake_label = dns_cfg.map_or(g.dash, |d| {
                    if d.fake_ip {
                        "198.18.0.0/15"
                    } else {
                        t("Off")
                    }
                });
                f.render_widget(
                    Paragraph::new(Span::styled(
                        format!("fake-ip  {fake_label}"),
                        pal.fg(Role::TextMuted),
                    )),
                    Rect::new(x, y, w, 1),
                );
                y += 2;
                if let Some(cfg) = dns_cfg {
                    let all_servers = cfg
                        .proxy_nameserver
                        .iter()
                        .chain(cfg.direct_nameserver.iter())
                        .chain(cfg.fallback.iter());
                    for srv in all_servers {
                        if y >= r.bottom() {
                            break;
                        }
                        f.render_widget(
                            Paragraph::new(Line::from(vec![
                                Span::styled(
                                    format!("{:<5} ", srv.transport),
                                    pal.fg(Role::Info).add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(
                                    text::truncate_cells(&srv.address, w.saturating_sub(6) as usize, g.ellipsis),
                                    pal.fg(Role::Text),
                                ),
                            ])),
                            Rect::new(x, y, w, 1),
                        );
                        y += 1;
                    }
                } else {
                    f.render_widget(
                        Paragraph::new(Span::styled(t("No resolver configuration reported"), pal.fg(Role::TextFaint))),
                        Rect::new(x, y, w, 1),
                    );
                }
            }
            DnsSideTab::Lookup => {
                let rec = RECORD_TYPES[self.dns_state.record % RECORD_TYPES.len()];
                let cursor = if self.dns_state.query_open { "▏" } else { "" };
                let tgt = if self.dns_state.target.is_empty() && !self.dns_state.query_open {
                    t("Press q to enter domain")
                } else {
                    &self.dns_state.target
                };
                f.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(format!("{} ", t("Domain")), pal.fg(Role::TextMuted)),
                        Span::styled(format!(" {tgt}{cursor} "), pal.sunken_style()),
                        Span::styled(format!("  {rec} ▾"), pal.fg(Role::Accent)),
                    ])),
                    Rect::new(x, y, w, 1),
                );
                y += 2;
                if let Some(err) = &self.dns_state.query_error {
                    f.render_widget(
                        Paragraph::new(Span::styled(
                            format!("{} {err}", g.fail),
                            pal.fg(Role::Danger),
                        )),
                        Rect::new(x, y, w, 1),
                    );
                } else if y < r.bottom() {
                    f.render_widget(
                        Paragraph::new(Line::from(key_hints(t("q edit · Tab type · Enter run")))),
                        Rect::new(x, y, w, 1),
                    );
                }
            }
            DnsSideTab::FakeIp => {
                let cursor = if self.dns_state.fakeip_editing {
                    "▏"
                } else {
                    ""
                };
                let ip_val = if self.dns_state.fakeip_input.is_empty() && !self.dns_state.fakeip_editing
                {
                    "198.18.0.1"
                } else {
                    &self.dns_state.fakeip_input
                };
                f.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled("IP ", pal.fg(Role::TextMuted)),
                        Span::styled(format!(" {ip_val}{cursor} "), pal.sunken_style()),
                    ])),
                    Rect::new(x, y, w, 1),
                );
                y += 2;
                if let Some(res) = &self.dns_state.fakeip_result {
                    f.render_widget(
                        Paragraph::new(Line::from(vec![
                            Span::styled("→ ", pal.fg(Role::TextFaint)),
                            Span::styled(
                                text::truncate_cells(res, w.saturating_sub(2) as usize, g.ellipsis),
                                pal.fg(Role::Info).add_modifier(Modifier::BOLD),
                            ),
                        ])),
                        Rect::new(x, y, w, 1),
                    );
                } else if y < r.bottom() {
                    f.render_widget(
                        Paragraph::new(Line::from(key_hints(t("i lookup IP · Enter resolve")))),
                        Rect::new(x, y, w, 1),
                    );
                }
            }
        }
    }

    fn render_dns_detail_sheet(&self, f: &mut Frame<'_>, area: Rect, query: Option<&DnsQuery>) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let sheet = sheet_rect(area);
        let inner = render_overlay_box(
            f,
            sheet,
            t("DNS query detail"),
            Role::Info,
            Some(Line::from(key_hints(t("Esc close")))),
        );
        if inner.width < 10 || inner.height < 2 {
            return;
        }
        let Some(q) = query else {
            return;
        };
        let x = inner.x + 1;
        let w = inner.width.saturating_sub(2);
        let mut y = inner.y;
        let rows = [
            (t("Domain"), q.domain.clone()),
            (t("Type"), q.query_type.clone()),
            (t("Source"), q.source.clone()),
            (t("Status"), q.status.clone()),
            (
                t("Resolver"),
                q.upstream.clone().unwrap_or_else(|| g.dash.to_owned()),
            ),
            (t("Latency"), format_latency(q.duration_us / 1000)),
        ];
        for (lbl, val) in rows {
            if y >= inner.bottom() {
                break;
            }
            f.render_widget(
                Paragraph::new(kv_line(lbl, vec![Span::styled(val, pal.fg(Role::Text))], 10)),
                Rect::new(x, y, w, 1),
            );
            y += 1;
        }
        y += 1;
        for ans in &q.answers {
            if y >= inner.bottom() {
                break;
            }
            f.render_widget(
                Paragraph::new(Span::styled(ans.clone(), pal.fg(Role::Info))),
                Rect::new(x, y, w, 1),
            );
            y += 1;
        }
    }
}

fn short_transport(addr: &str) -> &'static str {
    let lower = addr.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("h3://") {
        "DoH"
    } else if lower.starts_with("tls://") {
        "DoT"
    } else if lower.starts_with("quic://") {
        "DoQ"
    } else if lower.starts_with("tcp://") {
        "TCP"
    } else {
        "UDP"
    }
}
