//! Page 9: `Diagnostics` — inline segments `Health · Node test · Net tools` (DESIGN.md §1.3).
use super::super::shell::*;
use super::super::*;
use super::{draw_vdivider, split_lr};
use crate::client::doctor::DoctorSubview;
use crate::kit::card::{Card, SegmentTab};
use crate::kit::layout::Width;
use crate::kit::table::{render_table, CellVal, Column, TableOptions};
use crate::kit::text;
use crate::kit::theme::key_hints;
use crate::kit::tokens::{self, Role};
use astra_ipc::management::v2::HealthSeverity;
use ratatui::{
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
    Frame,
};

const NET_TOOLS: [&str; 8] = [
    "Ping",
    "TCP",
    "DNS",
    "Trace",
    "HTTP(S)",
    "Public IP",
    "Fake-IP",
    "Full check",
];

impl Ui {
    pub(super) fn key_page_diagnostics(&mut self, key: event::KeyEvent) -> Input {
        // When inline NodeTest or NetTools view is loaded, delegate keys to it first.
        if matches!(
            self.doctor.subview,
            DoctorSubview::NodeTest | DoctorSubview::NetTools
        ) {
            if let Some(view) = &mut self.overlays.diagnostics {
                let is_nav_key = key.modifiers.is_empty()
                    && matches!(key.code, KeyCode::Char('[' | ']'));
                if !is_nav_key {
                    if key.code == KeyCode::Esc && view.tools.is_none() {
                        self.overlays.diagnostics = None;
                        self.doctor.subview = DoctorSubview::Health;
                        return Input::Idle;
                    }
                    view.key(key);
                    return Input::Idle;
                }
            }
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Input::Idle;
        }
        match self.doctor.subview {
            DoctorSubview::Health => {
                let count = self.doctor.visible_items().len();
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.doctor.selected = self.doctor.selected.saturating_sub(1);
                        Input::Idle
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if count > 0 {
                            self.doctor.selected = (self.doctor.selected + 1).min(count - 1);
                        }
                        Input::Idle
                    }
                    KeyCode::Home => {
                        self.doctor.selected = 0;
                        Input::Idle
                    }
                    KeyCode::End | KeyCode::Char('G') => {
                        self.doctor.selected = count.saturating_sub(1);
                        Input::Idle
                    }
                    KeyCode::Enter | KeyCode::Char('F') => self.client.apply_selected_health_fix(),
                    KeyCode::Char('x') => {
                        self.client.ignore_selected_finding();
                        Input::Idle
                    }
                    KeyCode::Char('r') => self.client.recheck_health(),
                    _ => Input::Idle,
                }
            }
            DoctorSubview::NodeTest => match key.code {
                KeyCode::Enter => self.active_operation(Operation::Diagnostics),
                _ => Input::Idle,
            },
            DoctorSubview::NetTools => match key.code {
                KeyCode::Left | KeyCode::Char('h') => {
                    self.nettool_index = self.nettool_index.saturating_sub(1);
                    Input::Idle
                }
                KeyCode::Right | KeyCode::Char('l') => {
                    self.nettool_index = (self.nettool_index + 1).min(NET_TOOLS.len() - 1);
                    Input::Idle
                }
                KeyCode::Enter => self.active_operation(Operation::NetTools),
                _ => Input::Idle,
            },
        }
    }

    pub(super) fn render_page_diagnostics(&self, f: &mut Frame<'_>, area: Rect) {
        let segs = [
            SegmentTab::new(t("Health")),
            SegmentTab::new(t("Node test")),
            SegmentTab::new(t("Net tools")),
        ];
        let active_seg = self.doctor.subview.index();

        match self.doctor.subview {
            DoctorSubview::Health => self.render_diag_health(f, area, &segs, active_seg),
            DoctorSubview::NodeTest => self.render_diag_node_test(f, area, &segs, active_seg),
            DoctorSubview::NetTools => self.render_diag_net_tools(f, area, &segs, active_seg),
        }
    }

    fn render_diag_health(
        &self,
        f: &mut Frame<'_>,
        area: Rect,
        segs: &[SegmentTab],
        active_seg: usize,
    ) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let bp = Width::of(area.width);
        let single = bp == Width::Narrow;
        let (left_area, right_area, div_x) = if single {
            (area, None, None)
        } else {
            let (l, r, d) = split_lr(area, 58, 34);
            (l, Some(r), d)
        };

        let (ok, warn, err) = self.doctor.counts();
        let right_acc = vec![
            Span::styled(format!("{} {err} ", g.fail), pal.fg(Role::Danger)),
            Span::styled(format!("{} {warn} ", g.warn), pal.fg(Role::Warning)),
            Span::styled(format!("{} {ok} ", g.ok), pal.fg(Role::Success)),
        ];
        let left_focused = self.is_pane_focused(true) || single;
        let left_card = Card::new("")
            .focused(left_focused)
            .segments(segs, active_seg)
            .right(right_acc)
            .render(f, left_area);
        for (rect, idx) in left_card.segment_hits {
            self.hit(rect, Target::Segment(idx));
        }

        if self.doctor.loading {
            crate::kit::state::render_loading(
                f,
                left_card.inner,
                self.spinner(),
                t("Running health checks…"),
            );
            return;
        }
        if let Some(error) = &self.doctor.error {
            crate::kit::state::render_error(
                f,
                left_card.inner,
                error,
                Some(&format!("r {}", t("Retry"))),
            );
            return;
        }

        let items = self.doctor.visible_items();
        let cols = vec![
            Column::fixed("", 1),
            Column::fixed(t("Kind"), 12).priority(2),
            Column::flex(t("Check"), 16, 12),
        ];
        let rows: Vec<Vec<CellVal>> = items
            .iter()
            .map(|item| {
                let (icon, role) = match item.severity {
                    HealthSeverity::Ok => (g.ok, Role::Success),
                    HealthSeverity::Warn => (g.warn, Role::Warning),
                    HealthSeverity::Error => (g.fail, Role::Danger),
                };
                vec![
                    CellVal::styled(icon, pal.fg(role).add_modifier(Modifier::BOLD)),
                    CellVal::role(item.id.clone(), Role::TextFaint),
                    CellVal::plain(item.title.clone()),
                ]
            })
            .collect();
        let sel = (!rows.is_empty()).then_some(self.doctor.selected.min(rows.len().saturating_sub(1)));
        let rendered = render_table(
            f,
            left_card.inner,
            &cols,
            &rows,
            &TableOptions {
                selected: sel,
                focused: left_focused,
                empty_glyph: g.ok,
                empty_title: t("No health findings"),
                empty_keys: Some(&format!("r {}", t("Recheck"))),
                ..Default::default()
            },
        );
        self.hits.borrow_mut().bind_rows(&rendered, Target::HealthRow);

        if let Some(ra) = right_area {
            let right_card = Card::new(t("Detail"))
                .focused(self.is_pane_focused(false))
                .render(f, ra);
            let r = right_card.inner;
            if let Some(item) = sel.and_then(|i| items.get(i).copied()) {
                let (icon, role) = match item.severity {
                    HealthSeverity::Ok => (g.ok, Role::Success),
                    HealthSeverity::Warn => (g.warn, Role::Warning),
                    HealthSeverity::Error => (g.fail, Role::Danger),
                };
                let x = r.x + 1;
                let w = r.width.saturating_sub(2);
                let mut y = r.y;
                f.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            format!("{icon} "),
                            pal.fg(role).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            text::truncate_cells(&item.title, w.saturating_sub(2) as usize, g.ellipsis),
                            pal.fg(Role::Text).add_modifier(Modifier::BOLD),
                        ),
                    ])),
                    Rect::new(x, y, w, 1),
                );
                y += 2;
                if y < r.bottom() {
                    let body_h = r.bottom().saturating_sub(y + 2).max(1);
                    let detail = item
                        .explanation
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&item.summary);
                    f.render_widget(
                        Paragraph::new(detail)
                            .style(pal.fg(Role::TextMuted))
                            .wrap(Wrap { trim: false }),
                        Rect::new(x, y, w, body_h),
                    );
                }
                if r.height >= 4 {
                    let hint = if item.fix_id.is_some() {
                        t("F apply fix · x ignore · r recheck")
                    } else {
                        t("x ignore · r recheck")
                    };
                    f.render_widget(
                        Paragraph::new(Line::from(key_hints(hint))),
                        Rect::new(x, r.bottom() - 1, w, 1),
                    );
                }
            }
            draw_vdivider(f, area, div_x);
        }
    }

    fn render_diag_node_test(
        &self,
        f: &mut Frame<'_>,
        area: Rect,
        segs: &[SegmentTab],
        active_seg: usize,
    ) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let card = Card::new("")
            .focused(true)
            .segments(segs, active_seg)
            .right(vec![
                Span::styled("Enter", pal.fg(Role::Accent).add_modifier(Modifier::BOLD)),
                Span::styled(format!(" {} ", t("Run")), pal.fg(Role::TextMuted)),
            ])
            .render(f, area);
        for (rect, idx) in card.segment_hits {
            self.hit(rect, Target::Segment(idx));
        }
        if let Some(view) = &self.overlays.diagnostics {
            crate::diagnostics::render(view, f, card.inner);
        } else {
            crate::kit::state::render_empty(
                f,
                card.inner,
                g.star,
                t("Node A/B comparison test"),
                Some(t("Compare latency and reachability across nodes and targets")),
                Some(&format!("Enter {}", t("Start node test"))),
                Role::Accent,
            );
        }
    }

    fn render_diag_net_tools(
        &self,
        f: &mut Frame<'_>,
        area: Rect,
        segs: &[SegmentTab],
        active_seg: usize,
    ) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let card = Card::new("")
            .focused(true)
            .segments(segs, active_seg)
            .render(f, area);
        for (rect, idx) in card.segment_hits {
            self.hit(rect, Target::Segment(idx));
        }
        let r = card.inner;
        if r.width < 12 || r.height < 2 {
            return;
        }
        if let Some(view) = &self.overlays.diagnostics {
            if let Some(tools) = &view.tools {
                crate::nettools::render(tools, f, r);
                return;
            }
        }
        // Tool picker strip (`Ping · TCP · DNS · Trace · HTTP(S) · Public IP · Fake-IP · Full check`)
        let sel_st = pal
            .style(Role::OnAccent, Role::AccentBg)
            .add_modifier(Modifier::BOLD);
        let mut x = r.x + 1;
        for (idx, tool_name) in NET_TOOLS.iter().enumerate() {
            let lbl = format!(" {} ", t(tool_name));
            let lw = text::width(&lbl) as u16;
            if x + lw > r.right() {
                break;
            }
            let rect = Rect::new(x, r.y, lw, 1);
            f.render_widget(
                Paragraph::new(Span::styled(
                    lbl,
                    if idx == self.nettool_index {
                        sel_st
                    } else {
                        pal.fg(Role::TextMuted)
                    },
                )),
                rect,
            );
            self.hit(rect, Target::NetToolPick(idx));
            x = x.saturating_add(lw + 1);
        }

        let body = Rect::new(r.x, r.y + 2, r.width, r.height.saturating_sub(2));
        crate::kit::state::render_empty(
            f,
            body,
            g.chevron_r,
            t(NET_TOOLS[self.nettool_index % NET_TOOLS.len()]),
            Some(t("Press Enter to open interactive network diagnostics")),
            Some(&format!("←→ {} · Enter {}", t("tool"), t("launch"))),
            Role::Accent,
        );
    }
}
