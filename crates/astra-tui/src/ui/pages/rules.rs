//! Page 5: `Rules` — segments `Rules · TOML · Diff · Route test` + HistoryPicker sheet (DESIGN.md §1.3).
use super::super::layers::Handled;
use super::super::shell::*;
use super::super::*;
use super::{draw_vdivider, split_lr};
use crate::client::rules::RulesSubview;
use crate::kit::card::{Card, SegmentTab};
use crate::kit::layout::Width;
use crate::kit::overlay::{render_overlay_box, sheet_rect};
use crate::kit::table::{render_table, Align, CellVal, Column, TableOptions};
use crate::kit::text;
use crate::kit::theme::key_hints;
use crate::kit::tokens::{self, Role};
use ratatui::{
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

struct ParsedRule {
    index: usize,
    rule_type: String,
    payload: String,
    target: String,
    options: String,
    enabled: bool,
}

impl Ui {
    fn parsed_rules(&self) -> Vec<ParsedRule> {
        let Some(editor) = &self.rule_editor else {
            return Vec::new();
        };
        let text_src = editor.text();
        let Ok(doc) = toml::from_str::<toml::Value>(&text_src) else {
            return Vec::new();
        };
        let Some(arr) = doc.get("rules").and_then(|v| v.as_array()) else {
            return Vec::new();
        };
        arr.iter()
            .enumerate()
            .map(|(i, item)| {
                let kind = item
                    .get("kind")
                    .or_else(|| item.get("type"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("MATCH")
                    .to_ascii_uppercase();
                let payload = item
                    .get("value")
                    .or_else(|| item.get("payload"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                let target = item
                    .get("action")
                    .or_else(|| item.get("target"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("direct")
                    .to_owned();
                let enabled = item
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let options = if item.get("no_resolve").and_then(|v| v.as_bool()).unwrap_or(false) {
                    "no-resolve".to_owned()
                } else {
                    String::new()
                };
                ParsedRule {
                    index: i + 1,
                    rule_type: kind,
                    payload,
                    target,
                    options,
                    enabled,
                }
            })
            .collect()
    }

    pub(super) fn key_page_rules(&mut self, key: event::KeyEvent) -> Input {
        if self.rule_sim_focus {
            match key.code {
                KeyCode::Esc => self.rule_sim_focus = false,
                KeyCode::Backspace => {
                    self.rules.simulator.input.pop();
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.rules.simulator.input.clear();
                }
                KeyCode::Enter => {
                    self.rule_sim_focus = false;
                    return self.client.submit_explain_simulator();
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.rules.simulator.input.push(c);
                }
                _ => {}
            }
            return Input::Idle;
        }

        let alt = key.modifiers == KeyModifiers::ALT;
        let rules = self.parsed_rules();
        let count = rules.len();
        let cur = self
            .rules
            .selected_rule_index
            .unwrap_or(0)
            .min(count.saturating_sub(1));

        if alt && key.code == KeyCode::Up && cur > 0 && !self.is_direct_core() {
            self.rules.selected_rule_index = Some(cur - 1);
            return self.client.atomic_move_rule(cur, cur - 1);
        }
        if alt && key.code == KeyCode::Down && cur + 1 < count && !self.is_direct_core() {
            self.rules.selected_rule_index = Some(cur + 1);
            return self.client.atomic_move_rule(cur, cur + 1);
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Input::Idle;
        }

        if (self.rules.subview == RulesSubview::RouteTest
            || self.client.pane_focus == crate::client::navigation::PaneFocus::Right)
            && matches!(key.code, KeyCode::Enter | KeyCode::Char('i'))
        {
            self.rule_sim_focus = true;
            return Input::Idle;
        }

        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.rules.selected_rule_index = Some(cur.saturating_sub(1));
                Input::Idle
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if count > 0 {
                    self.rules.selected_rule_index = Some((cur + 1).min(count - 1));
                }
                Input::Idle
            }
            KeyCode::Home => {
                self.rules.selected_rule_index = Some(0);
                Input::Idle
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.rules.selected_rule_index = Some(count.saturating_sub(1));
                Input::Idle
            }
            KeyCode::Char('e') | KeyCode::Enter if !self.is_direct_core() => {
                self.rules.subview = RulesSubview::Toml;
                self.ensure_rule_editor()
            }
            KeyCode::Char('a') if !self.is_direct_core() => {
                self.rules.subview = RulesSubview::Toml;
                self.ensure_rule_editor()
            }
            KeyCode::Delete if !self.is_direct_core() && cur < count => {
                self.client.atomic_delete_rule(cur)
            }
            KeyCode::Char('E') if !self.is_direct_core() => Input::ExternalEditor,
            _ => Input::Idle,
        }
    }

    pub(super) fn render_page_rules(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let bp = Width::of(f.area().width);
        let dirty = self.rule_editor.as_ref().is_some_and(Editor::is_dirty);

        let (segs, active_seg) = if self.is_direct_core() {
            (vec![SegmentTab::new(t("Route test"))], 0usize)
        } else {
            (
                vec![
                    SegmentTab::new(t("Rules")).dirty(dirty),
                    SegmentTab::new("TOML").dirty(dirty),
                    SegmentTab::new("Diff"),
                    SegmentTab::new(t("Route test")),
                ],
                self.rules.subview.index(),
            )
        };

        let subview = if self.is_direct_core() {
            RulesSubview::RouteTest
        } else {
            self.rules.subview
        };

        let show_side_sim = bp == Width::Wide && subview == RulesSubview::Rules;
        let (left_area, right_area, div_x) = if show_side_sim {
            let (l, r, d) = split_lr(area, 62, 42);
            (l, Some(r), d)
        } else {
            (area, None, None)
        };

        let rules = self.parsed_rules();
        let left_focused = self.is_pane_focused(true);
        let right_acc = if self.is_direct_core() {
            Vec::new()
        } else {
            vec![Span::styled(
                format!("{} {} ", rules.len(), t("rules")),
                pal.fg(Role::TextFaint),
            )]
        };
        let left_card = Card::new("")
            .focused(left_focused)
            .segments(&segs, active_seg)
            .right(right_acc)
            .render(f, left_area);
        for (rect, idx) in left_card.segment_hits {
            self.hit(rect, Target::Segment(idx));
        }

        match subview {
            RulesSubview::Rules => {
                let target_w = rules
                    .iter()
                    .map(|r| text::width(&r.target))
                    .max()
                    .unwrap_or(8)
                    .max(text::width(t("Target")))
                    .clamp(10, 20) as u16;
                let cols = vec![
                    Column::fixed("#", 3).priority(2).align(Align::Right),
                    Column::fixed(t("Type"), 14),
                    Column::flex(t("Payload"), 14, 10),
                    Column::fixed(t("Target"), target_w),
                    Column::fixed(t("Options"), 10).priority(3),
                ];
                let rows: Vec<Vec<CellVal>> = rules
                    .iter()
                    .map(|r| {
                        let type_role = if r.enabled {
                            Role::Info
                        } else {
                            Role::TextFaint
                        };
                        let target_role = if !r.enabled {
                            Role::TextFaint
                        } else if r.target.eq_ignore_ascii_case("direct") {
                            Role::TextMuted
                        } else if r.target.eq_ignore_ascii_case("block")
                            || r.target.eq_ignore_ascii_case("reject")
                        {
                            Role::Danger
                        } else {
                            Role::Accent
                        };
                        vec![
                            CellVal::role(r.index.to_string(), Role::TextFaint),
                            CellVal::role(r.rule_type.clone(), type_role),
                            CellVal::role(
                                if r.payload.is_empty() {
                                    g.dash.to_owned()
                                } else {
                                    r.payload.clone()
                                },
                                if r.enabled {
                                    Role::Text
                                } else {
                                    Role::TextFaint
                                },
                            ),
                            CellVal::role(r.target.clone(), target_role),
                            CellVal::role(r.options.clone(), Role::TextFaint),
                        ]
                    })
                    .collect();
                let sel = (!rows.is_empty()).then_some(
                    self.rules
                        .selected_rule_index
                        .unwrap_or(0)
                        .min(rows.len().saturating_sub(1)),
                );
                let rendered = render_table(
                    f,
                    left_card.inner,
                    &cols,
                    &rows,
                    &TableOptions {
                        selected: sel,
                        focused: left_focused,
                        empty_glyph: g.dash,
                        empty_title: t("No routing rules"),
                        empty_keys: Some(&format!("e {}", t("edit"))),
                        ..Default::default()
                    },
                );
                self.hits.borrow_mut().bind_rows(&rendered, Target::RuleRow);
            }
            RulesSubview::Toml => {
                if let Some(editor) = &self.rule_editor {
                    crate::editor::render(editor, f, left_card.inner);
                } else {
                    crate::kit::state::render_empty(
                        f,
                        left_card.inner,
                        g.dash,
                        t("Loading routing rules…"),
                        None,
                        None,
                        Role::TextMuted,
                    );
                }
            }
            RulesSubview::Diff => {
                self.render_rules_diff(f, left_card.inner);
            }
            RulesSubview::RouteTest => {
                self.render_route_test(f, left_card.inner);
            }
        }

        if let Some(sim_area) = right_area {
            let sim_card = Card::new(t("Route test"))
                .focused(self.is_pane_focused(false) || self.rule_sim_focus)
                .render(f, sim_area);
            self.render_route_test(f, sim_card.inner);
            draw_vdivider(f, area, div_x);
        }
    }

    fn render_rules_diff(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let Some(editor) = &self.rule_editor else {
            return;
        };
        let orig: Vec<&str> = editor.original.lines().collect();
        let current_txt = editor.text();
        let curr: Vec<&str> = current_txt.lines().collect();
        if orig == curr {
            crate::kit::state::render_empty(
                f,
                area,
                tokens::glyphs().ok,
                t("No unsaved changes"),
                None,
                None,
                Role::TextFaint,
            );
            return;
        }
        let mut lines: Vec<Line<'static>> = Vec::new();
        let max_len = orig.len().max(curr.len());
        for i in 0..max_len {
            match (orig.get(i), curr.get(i)) {
                (Some(a), Some(b)) if a == b => {
                    lines.push(Line::styled(format!("  {a}"), pal.fg(Role::TextMuted)));
                }
                (Some(a), Some(b)) => {
                    lines.push(Line::styled(format!("- {a}"), pal.fg(Role::Danger)));
                    lines.push(Line::styled(format!("+ {b}"), pal.fg(Role::Success)));
                }
                (Some(a), None) => {
                    lines.push(Line::styled(format!("- {a}"), pal.fg(Role::Danger)));
                }
                (None, Some(b)) => {
                    lines.push(Line::styled(format!("+ {b}"), pal.fg(Role::Success)));
                }
                (None, None) => {}
            }
        }
        f.render_widget(Paragraph::new(lines), area);
    }

    fn render_route_test(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let g = pal.glyphs();
        if area.width < 12 || area.height < 3 {
            return;
        }
        let x = area.x + 1;
        let w = area.width.saturating_sub(2);
        let mut y = area.y;

        let cursor = if self.rule_sim_focus { "▏" } else { "" };
        let val = if self.rules.simulator.input.is_empty() && !self.rule_sim_focus {
            "api.openai.com:443"
        } else {
            &self.rules.simulator.input
        };
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(format!("{:<8} ", t("Query")), pal.fg(Role::TextMuted)),
                Span::styled(
                    format!(" {val}{cursor} "),
                    if self.rule_sim_focus {
                        pal.sunken_style()
                            .patch(pal.fg(Role::Accent))
                            .add_modifier(Modifier::BOLD)
                    } else {
                        pal.sunken_style()
                    },
                ),
            ])),
            Rect::new(x, y, w, 1),
        );
        y += 2;
        if let Some(err) = &self.rules.simulator.error {
            f.render_widget(
                Paragraph::new(Span::styled(
                    format!("{} {err}", g.fail),
                    pal.fg(Role::Danger),
                )),
                Rect::new(x, y, w, 1),
            );
            return;
        }
        if self.rules.simulator.loading {
            f.render_widget(
                Paragraph::new(Span::styled(
                    format!("{} {}", self.spinner(), t("Evaluating route…")),
                    pal.fg(Role::Accent),
                )),
                Rect::new(x, y, w, 1),
            );
            return;
        }
        if let Some(res) = &self.rules.simulator.result {
            f.render_widget(
                Paragraph::new(Span::styled(
                    t("Route test result"),
                    pal.fg(Role::TextFaint).add_modifier(Modifier::BOLD),
                )),
                Rect::new(x, y, w, 1),
            );
            y += 1;
            if y < area.bottom() {
                let matched_label = res
                    .condition
                    .as_ref()
                    .map(|(k, v)| format!("{k} = {v}"))
                    .unwrap_or_else(|| res.path.clone());
                f.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            format!("{} ", g.ok),
                            pal.fg(Role::Success).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(matched_label, pal.fg(Role::Info)),
                    ])),
                    Rect::new(x, y, w, 1),
                );
                y += 1;
            }
            if y < area.bottom() {
                f.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled("  └ ", pal.fg(Role::Line)),
                        Span::styled(
                            crate::client::explanation::action(&res.action),
                            pal.fg(Role::Accent).add_modifier(Modifier::BOLD),
                        ),
                    ])),
                    Rect::new(x, y, w, 1),
                );
            }
        } else if y < area.bottom() {
            f.render_widget(
                Paragraph::new(Line::from(key_hints(t("Enter edit query · Enter run")))),
                Rect::new(x, y, w, 1),
            );
        }
    }

    pub(in crate::ui) fn key_history_picker_layer(&mut self, key: event::KeyEvent) -> Handled {
        if !self.persistent_rollback.picker_open {
            return Handled::Pass;
        }
        let count = self.persistent_rollback.revisions.len();
        match key.code {
            KeyCode::Esc => return Handled::Close,
            KeyCode::Up | KeyCode::Char('k') => {
                self.persistent_rollback.selected =
                    self.persistent_rollback.selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if count > 0 {
                    self.persistent_rollback.selected =
                        (self.persistent_rollback.selected + 1).min(count - 1);
                }
            }
            KeyCode::Enter => {
                if let Some(rev) = self
                    .persistent_rollback
                    .revisions
                    .get(self.persistent_rollback.selected)
                    .map(|r| r.revision)
                {
                    if let Some(name) = self.active_core().map(|r| r.instance.name.clone()) {
                        self.persistent_rollback.picker_open = false;
                        return Handled::Consumed(Input::Run(
                            Action::Rollback {
                                name,
                                revision: rev,
                            },
                            None,
                        ));
                    }
                }
            }
            _ => {}
        }
        Handled::Consumed(Input::Idle)
    }

    pub(in crate::ui) fn render_history_picker(&self, f: &mut Frame<'_>) {
        if !self.persistent_rollback.picker_open {
            return;
        }
        let pal = tokens::active();
        let sheet = sheet_rect(f.area());
        let hints = Line::from(key_hints(t("↑↓ select · Enter rollback · Esc close")));
        let inner = render_overlay_box(f, sheet, t("Configuration history"), Role::Accent, Some(hints));
        if inner.width < 10 || inner.height < 2 {
            return;
        }
        let raised = pal.raised_style();
        if self.persistent_rollback.revisions.is_empty() {
            f.render_widget(
                Paragraph::new(Span::styled(
                    format!(" {}", t("No saved revisions")),
                    raised.patch(pal.fg(Role::TextFaint)),
                )),
                Rect::new(inner.x, inner.y, inner.width, 1),
            );
            return;
        }
        for (i, rev) in self
            .persistent_rollback
            .revisions
            .iter()
            .take(inner.height as usize)
            .enumerate()
        {
            let is_sel = i == self.persistent_rollback.selected;
            let st = if is_sel {
                pal.style(Role::OnAccent, Role::AccentBg)
                    .add_modifier(Modifier::BOLD)
            } else {
                raised
            };
            let line = format!(" #{} · {}", rev.revision, rev.summary);
            f.render_widget(
                Paragraph::new(Span::styled(
                    text::truncate_cells(&line, inner.width as usize, pal.glyphs().ellipsis),
                    st,
                ))
                .style(st),
                Rect::new(inner.x, inner.y + i as u16, inner.width, 1),
            );
        }
    }
}
