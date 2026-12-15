//! Page 2: `Proxies` — segments `Groups` · `Nodes` + relay ChainEditor sheet (DESIGN.md §1.3).
use super::super::layers::Handled;
use super::super::shell::*;
use super::super::*;
use super::{draw_vdivider, split_lr};
use crate::client::navigation::PaneFocus;
use crate::client::proxies::ProxiesSubview;
use crate::kit::badge::{format_bytes, latency_span, protocol_badge};
use crate::kit::card::{Card, SegmentTab};
use crate::kit::layout::Width;
use crate::kit::overlay::{render_overlay_box, sheet_rect};
use crate::kit::table::{render_table, Align, CellVal, Column, TableOptions};
use crate::kit::text;
use crate::kit::theme::key_hints;
use crate::kit::tokens::{self, Role};
use astra_model::runtime::Command;
use ratatui::{
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

impl Ui {
    pub(in crate::ui) fn select_current_proxy_member(&mut self) -> Input {
        let Some(group) = self.selected_proxy_group().cloned() else {
            return Input::Idle;
        };
        let members = self.proxies.sorted_members(&group);
        let Some(member) = members.get(self.proxies.member_selection) else {
            return Input::Idle;
        };
        let prev = group.selected.clone();
        let instance = self.runtime.instance.clone();
        if let Some(previous_member) = prev {
            self.record_transient_undo(
                format!("{} → {}", group.name, member.name),
                crate::client::undo::InverseRuntimeOp::Select {
                    instance,
                    group: group.name.clone(),
                    previous_member,
                },
            );
        }
        self.runtime_action(Command::Select {
            group: group.name,
            member: member.name.clone(),
        })
    }

    pub(super) fn key_page_proxies(&mut self, key: event::KeyEvent) -> Input {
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
            return Input::Idle;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Input::Idle;
        }

        match self.proxies.subview {
            ProxiesSubview::Groups => self.key_proxies_groups(key),
            ProxiesSubview::Nodes => self.key_proxies_nodes(key),
        }
    }

    fn key_proxies_groups(&mut self, key: event::KeyEvent) -> Input {
        let group_count = self.live().map_or(0, |s| s.groups.len());
        let member_count = self
            .selected_proxy_group()
            .map(|g| self.proxies.sorted_members(g).len())
            .unwrap_or(0);
        let right = self.client.pane_focus == PaneFocus::Right;

        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if right {
                    self.proxies.member_selection = self.proxies.member_selection.saturating_sub(1);
                } else {
                    self.live_state.group_selection =
                        self.live_state.group_selection.saturating_sub(1);
                    self.proxies.member_selection = 0;
                }
                Input::Idle
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if right && member_count > 0 {
                    self.proxies.member_selection =
                        (self.proxies.member_selection + 1).min(member_count - 1);
                } else if !right && group_count > 0 {
                    self.live_state.group_selection =
                        (self.live_state.group_selection + 1).min(group_count - 1);
                    self.proxies.member_selection = 0;
                }
                Input::Idle
            }
            KeyCode::Home => {
                if right {
                    self.proxies.member_selection = 0;
                } else {
                    self.live_state.group_selection = 0;
                    self.proxies.member_selection = 0;
                }
                Input::Idle
            }
            KeyCode::End | KeyCode::Char('G') => {
                if right {
                    self.proxies.member_selection = member_count.saturating_sub(1);
                } else {
                    self.live_state.group_selection = group_count.saturating_sub(1);
                    self.proxies.member_selection = 0;
                }
                Input::Idle
            }
            KeyCode::Enter => {
                if !right {
                    self.client.pane_focus = PaneFocus::Right;
                    if let Some(grp) = self.selected_proxy_group() {
                        let members = self.proxies.sorted_members(grp);
                        if let Some(sel_name) = grp.selected.as_deref() {
                            if let Some(pos) = members.iter().position(|m| m.name == sel_name) {
                                self.proxies.member_selection = pos;
                            }
                        }
                    }
                    Input::Idle
                } else {
                    self.select_current_proxy_member()
                }
            }
            KeyCode::Char('t') => {
                if right {
                    self.client.test_selected_proxy_node()
                } else {
                    self.client.test_selected_group_with_progress()
                }
            }
            KeyCode::Char('T') => self.client.test_selected_group_with_progress(),
            KeyCode::Char('f') => self.client.select_fastest_in_selected_group(),
            KeyCode::Char('o') => {
                self.client.cycle_proxy_sort();
                Input::Idle
            }
            KeyCode::Char('c') => {
                self.client.open_chain_editor();
                Input::Idle
            }
            KeyCode::Char('e') if !self.is_direct_core() => {
                self.proxies.subview = ProxiesSubview::Nodes;
                self.ensure_node_editor()
            }
            KeyCode::Char('y') => {
                if let Some(grp) = self.selected_proxy_group() {
                    let members = self.proxies.sorted_members(grp);
                    if let Some(m) = members.get(self.proxies.member_selection) {
                        let _ = crate::clipboard::copy(&m.name);
                        self.client.notify_info(format!("{}: {}", t("Copied"), m.name));
                    }
                }
                Input::Idle
            }
            KeyCode::Char('u' | 'U') if !self.is_direct_core() => {
                self.active_operation(Operation::UpdateSubscriptions)
            }
            _ => Input::Idle,
        }
    }

    fn key_proxies_nodes(&mut self, key: event::KeyEvent) -> Input {
        let source_count = self.node_sources.len().max(1);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.proxies.source_selection = self.proxies.source_selection.saturating_sub(1);
                Input::Idle
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.proxies.source_selection =
                    (self.proxies.source_selection + 1).min(source_count - 1);
                Input::Idle
            }
            KeyCode::Char('u' | 'U') => self.active_operation(Operation::UpdateSubscriptions),
            KeyCode::Char('a') => {
                self.prompt(Prompt::AttachNodeFile);
                Input::Idle
            }
            KeyCode::Char('i') => {
                self.prompt(Prompt::ImportNode(crate::client::import::MergeMode::Append));
                Input::Idle
            }
            KeyCode::Char('e') | KeyCode::Enter => self.ensure_node_editor(),
            _ => Input::Idle,
        }
    }

    pub(super) fn render_page_proxies(&self, f: &mut Frame<'_>, area: Rect) {
        let nodes_dirty = self.node_editor.as_ref().is_some_and(Editor::is_dirty)
            || self.node_drafts.values().any(|d| d.editor.is_dirty());
        let segs: Vec<SegmentTab> = if self.is_direct_core() {
            vec![SegmentTab::new(t("Groups"))]
        } else {
            vec![
                SegmentTab::new(t("Groups")),
                SegmentTab::new(t("Nodes")).dirty(nodes_dirty),
            ]
        };
        let active_seg = if self.is_direct_core() {
            0
        } else {
            self.proxies.subview.index()
        };

        if active_seg == 1 {
            self.render_proxies_nodes(f, area, &segs);
        } else {
            self.render_proxies_groups(f, area, &segs);
        }
    }

    fn render_proxies_groups(&self, f: &mut Frame<'_>, area: Rect, segs: &[SegmentTab]) {
        if self.render_live_guard(f, area) {
            return;
        }
        let pal = tokens::active();
        let g = pal.glyphs();
        let bp = Width::of(area.width);
        let single = bp == Width::Narrow;
        let snap = self.live().unwrap();

        let gi = self
            .live_state
            .group_selection
            .min(snap.groups.len().saturating_sub(1));
        let selected_group = snap.groups.get(gi);

        let group_cols = vec![
            Column::flex(t("Name"), 10, 8),
            Column::fixed(t("Type"), 9).priority(3),
            Column::flex(t("Selected"), 12, 8).priority(2),
            Column::fixed(t("Latency"), 9).align(Align::Right),
        ];
        let testing_group = self
            .proxies
            .test_progress
            .as_ref()
            .filter(|p| p.active)
            .map(|p| p.group.as_str());
        let group_rows: Vec<Vec<CellVal>> = snap
            .groups
            .iter()
            .map(|grp| {
                let sel_name = grp.selected.as_deref().unwrap_or(g.dash);
                let sel_mem = grp.members.iter().find(|m| m.name == sel_name);
                let testing = testing_group == Some(grp.name.as_str());
                let lat = latency_span(
                    sel_mem.and_then(|m| m.delay_ms),
                    sel_mem.is_some_and(|m| m.alive == Some(false)),
                    testing,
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

        let members = selected_group
            .map(|grp| self.proxies.sorted_members(grp))
            .unwrap_or_default();
        let mi = self
            .proxies
            .member_selection
            .min(members.len().saturating_sub(1));
        let selected_member_name = selected_group.and_then(|grp| grp.selected.as_deref());

        let mem_cols = vec![
            Column::fixed("", 1),
            Column::flex(t("Name"), 14, 10),
            Column::fixed(t("Protocol"), 8).priority(2),
            Column::fixed(t("Latency"), 9).align(Align::Right),
            Column::fixed(t("Session"), 8).priority(3).align(Align::Right),
        ];
        let mem_rows: Vec<Vec<CellVal>> = members
            .iter()
            .map(|m| {
                let is_active = selected_member_name == Some(m.name.as_str());
                let proto = protocol_badge(infer_member_protocol(&m.name));
                let lat = latency_span(
                    m.delay_ms,
                    m.alive == Some(false),
                    false,
                    self.spinner(),
                );
                let session_bytes = self
                    .runtime
                    .telemetry
                    .as_ref()
                    .and_then(|t| t.traffic.as_ref())
                    .and_then(|tr| tr.nodes.as_ref())
                    .and_then(|map| map.get(&m.name))
                    .map(|n| format_bytes(n.session, true))
                    .unwrap_or_else(|| g.dash.to_owned());
                vec![
                    CellVal::styled(
                        if is_active {
                            g.running.to_owned()
                        } else {
                            " ".to_owned()
                        },
                        pal.fg(Role::Accent).add_modifier(Modifier::BOLD),
                    ),
                    CellVal::styled(
                        m.name.clone(),
                        if is_active {
                            pal.fg(Role::Accent).add_modifier(Modifier::BOLD)
                        } else {
                            pal.fg(Role::Text)
                        },
                    ),
                    CellVal::styled(proto.content.to_string(), proto.style),
                    CellVal::styled(lat.content.to_string(), lat.style),
                    CellVal::role(session_bytes, Role::TextMuted),
                ]
            })
            .collect();

        if single {
            if self.client.pane_focus == PaneFocus::Left {
                let card = Card::new("")
                    .focused(true)
                    .segments(segs, 0)
                    .render(f, area);
                for (rect, idx) in card.segment_hits {
                    self.hit(rect, Target::Segment(idx));
                }
                let rendered = render_table(
                    f,
                    card.inner,
                    &group_cols,
                    &group_rows,
                    &TableOptions {
                        selected: (!group_rows.is_empty()).then_some(gi),
                        focused: true,
                        empty_title: t("No proxy groups"),
                        ..Default::default()
                    },
                );
                self.hits.borrow_mut().bind_rows(&rendered, Target::ProxyGroup);
            } else {
                let title = selected_group.map_or_else(
                    || t("Members").to_owned(),
                    |grp| format!("‹ {} · {}", grp.name, grp.mode),
                );
                let card = Card::new(title).focused(true).render(f, area);
                let rendered = render_table(
                    f,
                    card.inner,
                    &mem_cols,
                    &mem_rows,
                    &TableOptions {
                        selected: (!mem_rows.is_empty()).then_some(mi),
                        focused: true,
                        empty_title: t("No nodes"),
                        ..Default::default()
                    },
                );
                self.hits
                    .borrow_mut()
                    .bind_rows(&rendered, Target::ProxyMember);
            }
            return;
        }

        let left_pct = if bp == Width::Wide { 36 } else { 40 };
        let (left_area, right_area, div_x) = split_lr(area, left_pct, 28);
        let left_focused = self.is_pane_focused(true);
        let right_focused = self.is_pane_focused(false);

        let left_card = Card::new("")
            .focused(left_focused)
            .segments(segs, 0)
            .render(f, left_area);
        for (rect, idx) in left_card.segment_hits {
            self.hit(rect, Target::Segment(idx));
        }
        let left_rows = render_table(
            f,
            left_card.inner,
            &group_cols,
            &group_rows,
            &TableOptions {
                selected: (!group_rows.is_empty()).then_some(gi),
                focused: left_focused,
                empty_title: t("No proxy groups"),
                ..Default::default()
            },
        );
        self.hits
            .borrow_mut()
            .bind_rows(&left_rows, Target::ProxyGroup);

        let right_title = selected_group.map_or_else(
            || t("Members").to_owned(),
            |grp| format!("{}  {} · {}", grp.name, grp.mode, members.len()),
        );
        let mut right_acc = Vec::new();
        if let Some(prog) = self.proxies.test_progress.as_ref().filter(|p| p.active) {
            right_acc.push(Span::styled(
                format!("{} {} ", self.spinner(), prog.detail),
                pal.fg(Role::Accent),
            ));
        } else {
            right_acc.push(Span::styled(
                format!("{}: {} ", t("Sort"), t(self.proxies.sort.label())),
                pal.fg(Role::TextFaint),
            ));
        }
        let filter_footer = (!self.proxies.filter.is_empty())
            .then(|| format!("{} · / \"{}\"", members.len(), self.proxies.filter));
        let right_card = Card::new(right_title)
            .focused(right_focused)
            .right(right_acc)
            .render(f, right_area);
        let right_rows = render_table(
            f,
            right_card.inner,
            &mem_cols,
            &mem_rows,
            &TableOptions {
                selected: (!mem_rows.is_empty()).then_some(mi),
                focused: right_focused,
                footer: filter_footer.as_deref(),
                empty_title: t("No matching nodes"),
                ..Default::default()
            },
        );
        self.hits
            .borrow_mut()
            .bind_rows(&right_rows, Target::ProxyMember);
        draw_vdivider(f, area, div_x);
    }

    fn render_proxies_nodes(&self, f: &mut Frame<'_>, area: Rect, segs: &[SegmentTab]) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let bp = Width::of(area.width);
        let single = bp == Width::Narrow;

        if single {
            if let Some(editor) = &self.node_editor {
                crate::editor::render(editor, f, area);
                return;
            }
            let card = Card::new("")
                .focused(true)
                .segments(segs, 1)
                .render(f, area);
            for (rect, idx) in card.segment_hits {
                self.hit(rect, Target::Segment(idx));
            }
            self.render_node_sources_table(f, card.inner, true);
            return;
        }

        let (left_area, right_area, div_x) = split_lr(area, 36, 26);
        let left_focused = self.is_pane_focused(true);
        let left_card = Card::new("")
            .focused(left_focused)
            .segments(segs, 1)
            .render(f, left_area);
        for (rect, idx) in left_card.segment_hits {
            self.hit(rect, Target::Segment(idx));
        }
        self.render_node_sources_table(f, left_card.inner, left_focused);

        if let Some(editor) = &self.node_editor {
            crate::editor::render(editor, f, right_area);
        } else {
            let right_card = Card::new(t("Nodes"))
                .focused(self.is_pane_focused(false))
                .render(f, right_area);
            crate::kit::state::render_empty(
                f,
                right_card.inner,
                g.dash,
                t("Press Enter to edit node sources"),
                None,
                Some(&format!("Enter {} · i {} · u {}", t("edit"), t("import"), t("update"))),
                Role::TextMuted,
            );
        }
        draw_vdivider(f, area, div_x);
    }

    fn render_node_sources_table(&self, f: &mut Frame<'_>, area: Rect, focused: bool) {
        let pal = tokens::active();
        let cols = vec![
            Column::flex(t("Name"), 12, 8),
            Column::fixed(t("Kind"), 12).priority(2),
            Column::fixed(t("Count"), 5).align(Align::Right),
        ];
        let rows: Vec<Vec<CellVal>> = self
            .node_sources
            .iter()
            .map(|src| {
                let kind_str = if src.subscription_url.is_some() {
                    t("Subscription")
                } else {
                    match src.kind {
                        NodeSourceKind::Companion => t("Companion"),
                        NodeSourceKind::External => t("External"),
                    }
                };
                vec![
                    CellVal::styled(
                        src.relative_or_name.clone(),
                        pal.fg(Role::Text).add_modifier(Modifier::BOLD),
                    ),
                    CellVal::role(kind_str.to_owned(), Role::TextFaint),
                    CellVal::plain(src.outbound_count.to_string()),
                ]
            })
            .collect();
        let sel = (!rows.is_empty())
            .then_some(self.proxies.source_selection.min(rows.len().saturating_sub(1)));
        let rendered = render_table(
            f,
            area,
            &cols,
            &rows,
            &TableOptions {
                selected: sel,
                focused,
                empty_title: t("No node sources"),
                empty_keys: Some(&format!("a {} · i {}", t("attach"), t("import"))),
                ..Default::default()
            },
        );
        self.hits
            .borrow_mut()
            .bind_rows(&rendered, Target::ProxySource);
    }

    pub(in crate::ui) fn key_chain_editor_layer(&mut self, key: event::KeyEvent) -> Handled {
        if !self.proxies.chain_editor.open {
            return Handled::Pass;
        }
        let alt = key.modifiers == KeyModifiers::ALT;
        match key.code {
            KeyCode::Esc => return Handled::Close,
            KeyCode::Up if alt => {
                self.proxies.chain_editor.move_up();
            }
            KeyCode::Down if alt => {
                self.proxies.chain_editor.move_down();
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.proxies.chain_editor.selected_hop =
                    self.proxies.chain_editor.selected_hop.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let max = self.proxies.chain_editor.hops.len().saturating_sub(1);
                self.proxies.chain_editor.selected_hop =
                    (self.proxies.chain_editor.selected_hop + 1).min(max);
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

    pub(in crate::ui) fn render_chain_editor(&self, f: &mut Frame<'_>) {
        if !self.proxies.chain_editor.open {
            return;
        }
        let pal = tokens::active();
        let g = pal.glyphs();
        let sheet = sheet_rect(f.area());
        let title = format!("{} · {}", t("Relay chain"), self.proxies.chain_editor.group);
        let hints = Line::from(key_hints(t("Alt-↑↓ / J K move · Enter apply · Esc close")));
        let inner = render_overlay_box(f, sheet, &title, Role::Accent, Some(hints));
        if inner.width < 12 || inner.height < 3 {
            return;
        }
        let raised = pal.raised_style();
        let mut y = inner.y;
        f.render_widget(
            Paragraph::new(Span::styled(
                format!(" {}", t("QUIC protocols (HY2 / TUIC) must stay at hop 1.")),
                raised.patch(pal.fg(Role::TextMuted)),
            )),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y += 2;
        for (idx, (name, proto)) in self.proxies.chain_editor.hops.iter().enumerate() {
            if y >= inner.bottom().saturating_sub(1) {
                break;
            }
            let is_sel = idx == self.proxies.chain_editor.selected_hop;
            let row_st = if is_sel {
                pal.style(Role::OnAccent, Role::AccentBg)
                    .add_modifier(Modifier::BOLD)
            } else {
                raised
            };
            let proto_span = protocol_badge(proto);
            let line = Line::from(vec![
                Span::styled(format!(" #{} ", idx + 1), row_st),
                Span::styled(
                    text::truncate_cells(name, inner.width.saturating_sub(16) as usize, g.ellipsis),
                    row_st,
                ),
                Span::styled("  ", row_st),
                Span::styled(
                    proto_span.content.to_string(),
                    if is_sel { row_st } else { proto_span.style },
                ),
            ]);
            f.render_widget(
                Paragraph::new(line).style(row_st),
                Rect::new(inner.x, y, inner.width, 1),
            );
            y += 1;
        }
        if let Some(err) = &self.proxies.chain_editor.validation_error {
            f.render_widget(
                Paragraph::new(Span::styled(
                    format!(" {} {err}", g.fail),
                    raised.patch(pal.fg(Role::Danger)).add_modifier(Modifier::BOLD),
                )),
                Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1),
            );
        }
    }
}

fn infer_member_protocol(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("vless") {
        "vless"
    } else if lower.contains("vmess") {
        "vmess"
    } else if lower.contains("hysteria") || lower.contains("hy2") {
        "hysteria2"
    } else if lower.contains("trojan") {
        "trojan"
    } else if lower.contains("tuic") {
        "tuic"
    } else if lower.contains("wg") || lower.contains("wireguard") {
        "wireguard"
    } else if lower.contains("ss") || lower.contains("shadow") {
        "ss"
    } else if lower.contains("socks") {
        "socks5"
    } else if lower.contains("http") {
        "http"
    } else if lower == "direct" {
        "direct"
    } else if lower == "reject" || lower == "block" {
        "reject"
    } else {
        "proxy"
    }
}
