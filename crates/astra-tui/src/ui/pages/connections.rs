//! Page 3: `Connections` — toolbar, priority DataTable, and inspector pane/sheet (DESIGN.md §1.3).
use super::super::shell::*;
use super::super::*;
use super::{draw_vdivider, split_lr};
use crate::client::layout::PageId;
use crate::client::live::{ConnNetFilter, ConnSortField};
use crate::kit::badge::{
    chip, format_bytes, format_count, format_duration, format_rate, kv_line,
};
use crate::kit::card::Card;
use crate::kit::layout::Width;
use crate::kit::overlay::{render_overlay_box, sheet_rect};
use crate::kit::table::{render_table, Align, CellVal, Column, TableOptions};
use crate::kit::text;
use crate::kit::theme::key_hints;
use crate::kit::tokens::{self, Role};
use astra_model::runtime::{Command, Connection};
use ratatui::{
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

impl Ui {
    fn sorted_connections(&self) -> Vec<&Connection> {
        let mut list = self.client.visible_connections_at(CONNECTIONS);
        let asc = self.live_state.conn_sort_asc;
        match self.live_state.conn_sort {
            ConnSortField::Newest => {
                list.sort_by(|a, b| if asc { a.id.cmp(&b.id) } else { b.id.cmp(&a.id) });
            }
            ConnSortField::Download => {
                list.sort_by(|a, b| {
                    if asc {
                        a.download.cmp(&b.download)
                    } else {
                        b.download.cmp(&a.download)
                    }
                });
            }
            ConnSortField::Upload => {
                list.sort_by(|a, b| {
                    if asc {
                        a.upload.cmp(&b.upload)
                    } else {
                        b.upload.cmp(&a.upload)
                    }
                });
            }
            ConnSortField::Host => {
                list.sort_by(|a, b| {
                    if asc {
                        a.host.cmp(&b.host)
                    } else {
                        b.host.cmp(&a.host)
                    }
                });
            }
            ConnSortField::Duration => {
                list.sort_by(|a, b| {
                    if asc {
                        a.elapsed_ms.cmp(&b.elapsed_ms)
                    } else {
                        b.elapsed_ms.cmp(&a.elapsed_ms)
                    }
                });
            }
        }
        list
    }

    pub(super) fn key_page_connections(&mut self, key: event::KeyEvent) -> Input {
        if self.live_state.connection_filtering {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => self.live_state.connection_filtering = false,
                KeyCode::Backspace => {
                    self.live_state.connection_filter.pop();
                    self.live_state.connection_selection = 0;
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.live_state.connection_filter.clear();
                    self.live_state.connection_selection = 0;
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.live_state.connection_filter.push(c);
                    self.live_state.connection_selection = 0;
                }
                _ => {}
            }
            return Input::Idle;
        }
        if key.code == KeyCode::Esc && self.conn_detail_sheet {
            self.conn_detail_sheet = false;
            return Input::Idle;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Input::Idle;
        }
        let rows = self.sorted_connections();
        let count = rows.len();
        let selected_conn = rows
            .get(self.live_state.connection_selection.min(count.saturating_sub(1)))
            .map(|c| (*c).clone());

        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.live_state.connection_selection =
                    self.live_state.connection_selection.saturating_sub(1);
                Input::Idle
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if count > 0 {
                    self.live_state.connection_selection =
                        (self.live_state.connection_selection + 1).min(count - 1);
                }
                Input::Idle
            }
            KeyCode::Home => {
                self.live_state.connection_selection = 0;
                Input::Idle
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.live_state.connection_selection = count.saturating_sub(1);
                Input::Idle
            }
            KeyCode::Char(' ') => self.toggle_live_pause(),
            KeyCode::Char('n') => {
                self.live_state.conn_net_filter = self.live_state.conn_net_filter.next();
                self.live_state.connection_selection = 0;
                Input::Idle
            }
            KeyCode::Char('o') => {
                self.live_state.conn_sort = self.live_state.conn_sort.next();
                Input::Idle
            }
            KeyCode::Char('O') => {
                self.live_state.conn_sort_asc = !self.live_state.conn_sort_asc;
                Input::Idle
            }
            KeyCode::Enter => {
                self.conn_detail_sheet = !self.conn_detail_sheet;
                Input::Idle
            }
            KeyCode::Char('x') => {
                if let Some(conn) = selected_conn {
                    self.runtime_action(Command::Disconnect(Some(conn.id)))
                } else {
                    Input::Idle
                }
            }
            KeyCode::Char('X') => self.close_all_connections(),
            KeyCode::Char('r') => {
                if let Some(conn) = selected_conn {
                    self.rules.simulator.input = conn.host.clone();
                    self.rules.subview = crate::client::rules::RulesSubview::RouteTest;
                    return self.navigate_top_page_ui(PageId::Rules);
                }
                Input::Idle
            }
            KeyCode::Char('a') if !self.is_direct_core() => {
                if let Some(conn) = selected_conn {
                    return self.client.add_quick_rule_for_connection(
                        &conn,
                        crate::client::activity::QuickRuleAction::Proxy,
                    );
                }
                Input::Idle
            }
            KeyCode::Char('y') => {
                if let Some(conn) = selected_conn {
                    let _ = crate::clipboard::copy(&conn.host);
                    self.client
                        .notify_info(format!("{}: {}", t("Copied"), conn.host));
                }
                Input::Idle
            }
            _ => Input::Idle,
        }
    }

    pub(super) fn render_page_connections(&self, f: &mut Frame<'_>, area: Rect) {
        if self.render_live_guard(f, area) {
            return;
        }
        let pal = tokens::active();
        let g = pal.glyphs();
        let bp = Width::of(f.area().width);
        let wide = bp == Width::Wide && area.width >= 84;
        let conns = self.sorted_connections();
        let snap = self.connection_snapshot().unwrap();

        let (left_area, right_area, div_x) = if wide {
            let (l, r, d) = split_lr(area, 66, 46);
            (l, Some(r), d)
        } else {
            (area, None, None)
        };

        let mut right_acc = Vec::new();
        if self.live_state.frozen.is_some() {
            right_acc.push(Span::styled(
                format!("{} {} ", g.paused, t("Paused")),
                pal.fg(Role::Warning).add_modifier(Modifier::BOLD),
            ));
        }
        right_acc.push(Span::styled(
            format!(
                "{} {} · {} {} ",
                format_count(snap.active.max(conns.len()) as u64),
                t("active"),
                format_count(snap.total),
                t("total")
            ),
            pal.fg(Role::TextFaint),
        ));

        let left_focused = self.is_pane_focused(true);
        let card = Card::new(t("Connections"))
            .focused(left_focused)
            .right(right_acc)
            .render(f, left_area);
        let r = card.inner;
        if r.width < 10 || r.height < 2 {
            return;
        }

        // Toolbar row: / Filter  All TCP UDP    [ Close all ]
        let pad_x = u16::from(pal.density.is_comfortable());
        let mut tx = r.x + pad_x;
        let filter_txt = if self.live_state.connection_filter.is_empty() {
            t("Filter")
        } else {
            &self.live_state.connection_filter
        };
        let filter_spans = vec![
            Span::styled("/ ", pal.fg(Role::Accent).add_modifier(Modifier::BOLD)),
            Span::styled(
                text::truncate_cells(filter_txt, 18, g.ellipsis),
                if self.live_state.connection_filter.is_empty() {
                    pal.fg(Role::TextFaint)
                } else {
                    pal.fg(Role::Accent).add_modifier(Modifier::BOLD)
                },
            ),
            Span::raw("  "),
        ];
        let fw: u16 = filter_spans.iter().map(|s| s.width() as u16).sum();
        f.render_widget(
            Paragraph::new(Line::from(filter_spans)),
            Rect::new(tx, r.y, fw.min(r.width), 1),
        );
        tx = tx.saturating_add(fw);

        for (flt, lbl) in [
            (ConnNetFilter::All, t("All")),
            (ConnNetFilter::Tcp, "TCP"),
            (ConnNetFilter::Udp, "UDP"),
        ] {
            let sp = chip(lbl, self.live_state.conn_net_filter == flt);
            let cw = sp.width() as u16;
            if tx + cw + 14 < r.right() {
                let rect = Rect::new(tx, r.y, cw, 1);
                f.render_widget(Paragraph::new(sp), rect);
                self.hit(rect, Target::ConnNetChip(flt));
                tx = tx.saturating_add(cw);
            }
        }

        let close_lbl = format!("[ {} ]", t("Close all"));
        let clw = text::width(&close_lbl) as u16;
        if r.right().saturating_sub(clw + 1) > tx {
            let crect = Rect::new(r.right().saturating_sub(clw + 1), r.y, clw, 1);
            f.render_widget(
                Paragraph::new(Span::styled(close_lbl, pal.fg(Role::Danger))),
                crect,
            );
            self.hit(crect, Target::CloseAllConns);
        }

        let table_area = Rect::new(r.x, r.y + 1, r.width, r.height.saturating_sub(1));
        let cols = vec![
            Column::flex(t("Host"), 15, 16).middle_truncate(),
            Column::fixed(t("Process"), 10).priority(2),
            Column::flex(t("Chain"), 11, 10),
            Column::fixed(g.down, 7).priority(2).align(Align::Right),
            Column::fixed(g.up, 7).priority(3).align(Align::Right),
            Column::fixed(t("Rate"), 8).priority(3).align(Align::Right),
            Column::fixed(t("Duration"), 8).priority(2).align(Align::Right),
            Column::fixed(t("Net"), 4).priority(4),
            Column::fixed(t("Inbound"), 7).priority(4),
        ];
        let rows: Vec<Vec<CellVal>> = conns
            .iter()
            .map(|c| {
                let proc_name = c
                    .process
                    .as_ref()
                    .map(|p| p.name.as_str())
                    .unwrap_or(g.dash);
                let chain = c.outbound.clone();
                let age_secs = c.elapsed_ms / 1000;
                let avg_rate = if age_secs > 0 {
                    format_rate((c.upload + c.download) / age_secs.max(1), true)
                } else {
                    g.dash.to_owned()
                };
                vec![
                    CellVal::plain(c.host.clone()),
                    CellVal::role(proc_name.to_owned(), Role::TextMuted),
                    CellVal::role(chain, crate::theme::exit_role(&c.outbound)),
                    CellVal::role(format_bytes(c.download, true), Role::Download),
                    CellVal::role(format_bytes(c.upload, true), Role::Upload),
                    CellVal::role(avg_rate, Role::TextFaint),
                    CellVal::role(format_duration(age_secs), Role::TextMuted),
                    CellVal::role(c.network.to_ascii_uppercase(), Role::TextFaint),
                    CellVal::role(c.inbound.clone(), Role::TextFaint),
                ]
            })
            .collect();
        let sel = (!rows.is_empty()).then_some(
            self.live_state
                .connection_selection
                .min(rows.len().saturating_sub(1)),
        );
        let sort_col = match self.live_state.conn_sort {
            ConnSortField::Newest => None,
            ConnSortField::Host => Some((0, self.live_state.conn_sort_asc)),
            ConnSortField::Download => Some((3, self.live_state.conn_sort_asc)),
            ConnSortField::Upload => Some((4, self.live_state.conn_sort_asc)),
            ConnSortField::Duration => Some((6, self.live_state.conn_sort_asc)),
        };
        let active_total = snap.active.max(snap.connections.len());
        let footer = if snap.truncated || active_total > conns.len() {
            let not_shown = active_total.saturating_sub(conns.len());
            if !self.live_state.connection_filter.is_empty() {
                Some(format!(
                    "{} / {} · / \"{}\"",
                    conns.len(),
                    active_total,
                    self.live_state.connection_filter
                ))
            } else {
                Some(format!(
                    "{} / {} · +{} {}",
                    conns.len(),
                    active_total,
                    not_shown,
                    t("not shown")
                ))
            }
        } else {
            None
        };
        let rendered = render_table(
            f,
            table_area,
            &cols,
            &rows,
            &TableOptions {
                selected: sel,
                focused: left_focused,
                sort_col,
                footer: footer.as_deref(),
                empty_glyph: g.dash,
                empty_title: t("No active connections"),
                ..Default::default()
            },
        );
        self.hits
            .borrow_mut()
            .bind_rows(&rendered, Target::ConnectionRow);

        let selected_conn = sel.and_then(|i| conns.get(i).copied());
        if let Some(insp_area) = right_area {
            let insp_card = Card::new(t("Detail"))
                .focused(self.is_pane_focused(false))
                .render(f, insp_area);
            self.render_conn_detail_body(f, insp_card.inner, selected_conn);
            draw_vdivider(f, area, div_x);
        } else if self.conn_detail_sheet {
            let sheet = sheet_rect(area);
            let inner = render_overlay_box(
                f,
                sheet,
                t("Connection detail"),
                Role::Accent,
                Some(Line::from(key_hints(t("x close · r explain · Esc back")))),
            );
            self.render_conn_detail_body(f, inner, selected_conn);
        }
    }

    fn render_conn_detail_body(
        &self,
        f: &mut Frame<'_>,
        area: Rect,
        conn: Option<&Connection>,
    ) {
        let pal = tokens::active();
        let g = pal.glyphs();
        if area.width < 8 || area.height < 2 {
            return;
        }
        let Some(c) = conn else {
            crate::kit::state::render_empty(
                f,
                area,
                g.dash,
                t("Select a connection"),
                None,
                None,
                Role::TextFaint,
            );
            return;
        };
        let x = area.x + 1;
        let w = area.width.saturating_sub(2);
        let mut y = area.y;

        f.render_widget(
            Paragraph::new(Span::styled(
                text::truncate_middle(&c.host, w as usize),
                pal.fg(Role::Text).add_modifier(Modifier::BOLD),
            )),
            Rect::new(x, y, w, 1),
        );
        y += 2;
        if y < area.bottom() {
            f.render_widget(
                Paragraph::new(Span::styled(
                    t("Chain"),
                    pal.fg(Role::TextFaint).add_modifier(Modifier::BOLD),
                )),
                Rect::new(x, y, w, 1),
            );
            y += 1;
        }
        let hops = [
            (false, c.inbound.as_str()),
            (true, c.outbound.as_str()),
        ];
        for (is_final, val) in hops {
            if y >= area.bottom() {
                break;
            }
            let prefix = if is_final { "  └ " } else { "  " };
            let st = if is_final {
                pal.fg(crate::theme::exit_role(val))
                    .add_modifier(Modifier::BOLD)
            } else {
                pal.fg(Role::Text)
            };
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(prefix, pal.fg(Role::Line)),
                    Span::styled(
                        text::truncate_cells(val, w.saturating_sub(4) as usize, g.ellipsis),
                        st,
                    ),
                ])),
                Rect::new(x, y, w, 1),
            );
            y += 1;
        }
        y += 1;

        let kv_rows: Vec<(&str, Vec<Span<'static>>)> = vec![
            (
                t("Inbound"),
                vec![Span::styled(
                    format!("{} · {}", c.inbound, c.network.to_ascii_uppercase()),
                    pal.fg(Role::Text),
                )],
            ),
            (
                t("Source"),
                vec![Span::styled(
                    c.source.as_deref().unwrap_or(g.dash).to_owned(),
                    pal.fg(Role::TextMuted),
                )],
            ),
            (
                t("Process"),
                vec![Span::styled(
                    c.process
                        .as_ref()
                        .map(|p| p.name.as_str())
                        .unwrap_or(g.dash)
                        .to_owned(),
                    pal.fg(Role::Text),
                )],
            ),
            (
                t("Duration"),
                vec![Span::styled(
                    format_duration(c.elapsed_ms / 1000),
                    pal.fg(Role::Text),
                )],
            ),
            (
                t("Traffic"),
                vec![
                    Span::styled(
                        format!("{} {}  ", g.up, format_bytes(c.upload, false)),
                        pal.fg(Role::Upload),
                    ),
                    Span::styled(
                        format!("{} {}", g.down, format_bytes(c.download, false)),
                        pal.fg(Role::Download),
                    ),
                ],
            ),
        ];
        for (lbl, spans) in kv_rows {
            if y >= area.bottom().saturating_sub(1) {
                break;
            }
            f.render_widget(
                Paragraph::new(kv_line(lbl, spans, 10)),
                Rect::new(x, y, w, 1),
            );
            y += 1;
        }
        if area.height >= 4 {
            let hints = Line::from(crate::kit::theme::key_hints_fit(
                t("x close · r explain · a quick rule · y copy"),
                w as usize,
                "?",
            ));
            f.render_widget(
                Paragraph::new(hints),
                Rect::new(x, area.bottom() - 1, w, 1),
            );
        }
    }
}
