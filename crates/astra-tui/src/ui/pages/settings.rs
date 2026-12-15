//! Page `,`: `Settings` — 7 categories, live Appearance preview, and Layout editor (DESIGN.md §1.3 & §6).
use super::super::shell::*;
use super::super::*;
use super::{draw_vdivider, split_lr};
use crate::client::layout::{ModuleId, PageId};
use crate::client::navigation::PaneFocus;
use crate::client::preferences::{Accent, ColorDepth, Density, LanguageChoice, NavStyle, StartPage, ThemeId};
use crate::client::settings::{Field, SettingsCategory, SETTINGS_CATEGORIES, socket_path_byte_check};
use crate::kit::badge::{format_latency, latency_span, protocol_badge};
use crate::kit::card::Card;
use crate::kit::layout::Width;
use crate::kit::text;
use crate::kit::tokens::{self, Role};
use ratatui::{
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingItem {
    Field(Field),
    LayoutCard(ModuleId),
    LayoutPage(PageId),
    LayoutReset,
    ReadOnly(&'static str),
}

impl Ui {
    fn current_settings_category(&self) -> SettingsCategory {
        SETTINGS_CATEGORIES[self.settings_category.min(SETTINGS_CATEGORIES.len() - 1)]
    }

    fn settings_items_for(&self, cat: SettingsCategory) -> Vec<SettingItem> {
        match cat {
            SettingsCategory::General => {
                let mut v = vec![
                    SettingItem::Field(Field::Language),
                    SettingItem::Field(Field::StartPage),
                    SettingItem::Field(Field::ConfirmQuitDrafts),
                ];
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                v.push(SettingItem::Field(Field::StartupRegistration));
                #[cfg(any(windows, target_os = "macos"))]
                v.push(SettingItem::Field(Field::SilentStartup));
                v
            }
            SettingsCategory::Appearance => vec![
                SettingItem::Field(Field::Theme),
                SettingItem::Field(Field::Accent),
                SettingItem::Field(Field::Density),
                SettingItem::Field(Field::TransparentBackground),
                SettingItem::Field(Field::Colors),
                SettingItem::Field(Field::NavStyle),
                SettingItem::Field(Field::Motion),
            ],
            SettingsCategory::Layout => {
                let mut items = Vec::new();
                if let Some(ov) = self.preferences.layout.page(PageId::Overview) {
                    for slot in &ov.modules {
                        if slot.id != ModuleId::Status {
                            items.push(SettingItem::LayoutCard(slot.id));
                        }
                    }
                }
                for p in &self.preferences.layout.pages {
                    if p.id != PageId::Settings {
                        items.push(SettingItem::LayoutPage(p.id));
                    }
                }
                items.push(SettingItem::LayoutReset);
                items
            }
            SettingsCategory::Network => vec![
                SettingItem::Field(Field::ExitIp),
                SettingItem::Field(Field::ExitLatency),
                SettingItem::Field(Field::ExitInterval),
                SettingItem::Field(Field::ExitKeepAlive),
            ],
            SettingsCategory::EditorAndTerminal => vec![
                SettingItem::ReadOnly("external_editor"),
                SettingItem::Field(Field::Terminal),
                SettingItem::Field(Field::Mouse),
            ],
            SettingsCategory::StorageAndAudit => vec![
                SettingItem::ReadOnly("state_dir"),
                SettingItem::ReadOnly("socket_check"),
                SettingItem::ReadOnly("audit_count"),
            ],
            SettingsCategory::About => vec![
                SettingItem::ReadOnly("version"),
                SettingItem::ReadOnly("ipc"),
                SettingItem::ReadOnly("license"),
            ],
        }
    }

    pub(in crate::ui) fn activate_current_setting(&mut self, delta: isize) -> Input {
        let cat = self.current_settings_category();
        let items = self.settings_items_for(cat);
        let Some(&item) = items.get(self.settings_cursor.min(items.len().saturating_sub(1))) else {
            return Input::Idle;
        };
        match item {
            SettingItem::Field(field) => {
                if self.is_direct_core()
                    && matches!(
                        field,
                        Field::StartupRegistration | Field::SilentStartup
                    )
                {
                    self.client.notify_info(t("Requires the manager"));
                    return Input::Idle;
                }
                if let Some(range) = field.range() {
                    let cur = field.get(&self.preferences) as u16;
                    let next = range.nudge(cur, delta >= 0, false);
                    self.change_preferences(|p| field.set(p, usize::from(next)));
                } else {
                    let choices = field.choices();
                    if !choices.is_empty() {
                        let cur = field.get(&self.preferences) as isize;
                        let len = choices.len() as isize;
                        let next = (cur + delta).rem_euclid(len) as usize;
                        let prev = self.client.preferences.clone();
                        self.client.choose_setting(field, next);
                        self.apply_preferences(Some(&prev));
                    }
                }
            }
            SettingItem::LayoutCard(mid) => {
                self.change_preferences(|p| p.layout.toggle_module_visible(PageId::Overview, mid));
            }
            SettingItem::LayoutPage(pid) => {
                self.change_preferences(|p| p.layout.toggle_page_visible(pid));
            }
            SettingItem::LayoutReset => {
                self.change_preferences(|p| p.layout.reset());
                self.client.notify_info(t("Layout reset to default").to_owned());
            }
            SettingItem::ReadOnly(_) => {}
        }
        Input::Idle
    }

    pub(super) fn key_page_settings(&mut self, key: event::KeyEvent) -> Input {
        let alt = key.modifiers == KeyModifiers::ALT;
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let cat = self.current_settings_category();
        let items = self.settings_items_for(cat);
        let right = self.client.pane_focus == PaneFocus::Right;

        // Alt-↑ / Alt-↓ reorders Layout items!
        if alt && matches!(key.code, KeyCode::Up | KeyCode::Down) && cat == SettingsCategory::Layout
        {
            let delta = if key.code == KeyCode::Up { -1 } else { 1 };
            if let Some(&item) = items.get(self.settings_cursor.min(items.len().saturating_sub(1)))
            {
                match item {
                    SettingItem::LayoutCard(mid) => {
                        self.change_preferences(|p| p.layout.move_module(PageId::Overview, mid, delta));
                        let new_items = self.settings_items_for(cat);
                        if let Some(pos) = new_items.iter().position(|&e| e == item) {
                            self.settings_cursor = pos;
                        }
                    }
                    SettingItem::LayoutPage(pid) => {
                        self.change_preferences(|p| p.layout.move_page(pid, delta));
                        let new_items = self.settings_items_for(cat);
                        if let Some(pos) = new_items.iter().position(|&e| e == item) {
                            self.settings_cursor = pos;
                        }
                    }
                    _ => {}
                }
            }
            return Input::Idle;
        }

        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Input::Idle;
        }

        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if !right {
                    self.settings_category = self.settings_category.saturating_sub(1);
                    self.settings_cursor = 0;
                } else {
                    self.settings_cursor = self.settings_cursor.saturating_sub(1);
                }
                Input::Idle
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !right {
                    self.settings_category =
                        (self.settings_category + 1).min(SETTINGS_CATEGORIES.len() - 1);
                    self.settings_cursor = 0;
                } else if !items.is_empty() {
                    self.settings_cursor = (self.settings_cursor + 1).min(items.len() - 1);
                }
                Input::Idle
            }
            KeyCode::Right | KeyCode::Char('l') => {
                if !right {
                    self.client.pane_focus = PaneFocus::Right;
                    Input::Idle
                } else if shift {
                    if let Some(&SettingItem::Field(field)) = items.get(self.settings_cursor) {
                        if let Some(range) = field.range() {
                            let cur = field.get(&self.preferences) as u16;
                            let next = range.nudge(cur, true, true);
                            self.change_preferences(|p| field.set(p, usize::from(next)));
                            return Input::Idle;
                        }
                    }
                    self.activate_current_setting(1)
                } else {
                    self.activate_current_setting(1)
                }
            }
            KeyCode::Left | KeyCode::Char('h') => {
                if right {
                    if shift {
                        if let Some(&SettingItem::Field(field)) = items.get(self.settings_cursor) {
                            if let Some(range) = field.range() {
                                let cur = field.get(&self.preferences) as u16;
                                let next = range.nudge(cur, false, true);
                                self.change_preferences(|p| field.set(p, usize::from(next)));
                                return Input::Idle;
                            }
                        }
                    }
                    self.activate_current_setting(-1)
                } else {
                    Input::Idle
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if !right {
                    self.client.pane_focus = PaneFocus::Right;
                    Input::Idle
                } else {
                    self.activate_current_setting(1)
                }
            }
            KeyCode::Char('r') if cat == SettingsCategory::EditorAndTerminal => {
                self.request_terminal_scan();
                Input::Idle
            }
            _ => Input::Idle,
        }
    }

    pub(super) fn render_page_settings(&self, f: &mut Frame<'_>, area: Rect) {
        let pal = tokens::active();
        let g = pal.glyphs();
        let bp = Width::of(area.width);
        let single = bp == Width::Narrow;
        let (left_area, right_area, div_x) = if single {
            (None, area, None)
        } else {
            let (l, r, d) = split_lr(area, 26, 20);
            (Some(l), r, d)
        };

        let cat = self.current_settings_category();
        let left_focused = self.is_pane_focused(true);
        let right_focused = self.is_pane_focused(false) || single;

        if let Some(la) = left_area {
            let left_card = Card::new(t("Settings"))
                .focused(left_focused)
                .render(f, la);
            let lr = left_card.inner;
            let sel_foc = pal
                .style(Role::OnAccent, Role::AccentBg)
                .add_modifier(Modifier::BOLD);
            let sel_in = pal.bg(Role::SelSubtle);
            for (idx, c) in SETTINGS_CATEGORIES.iter().enumerate() {
                if idx as u16 >= lr.height {
                    break;
                }
                let is_sel = idx == self.settings_category;
                let row_rect = Rect::new(lr.x, lr.y + idx as u16, lr.width, 1);
                let st = if is_sel {
                    if left_focused { sel_foc } else { sel_in }
                } else {
                    pal.fg(Role::Text)
                };
                if is_sel {
                    f.render_widget(
                        Paragraph::new(" ".repeat(lr.width as usize)).style(st),
                        row_rect,
                    );
                }
                f.render_widget(
                    Paragraph::new(Span::styled(
                        format!(
                            " {}",
                            text::truncate_cells(
                                t(c.label()),
                                lr.width.saturating_sub(2) as usize,
                                g.ellipsis
                            )
                        ),
                        st,
                    )),
                    row_rect,
                );
                self.hit(row_rect, Target::SettingsCategory(idx));
            }
        }

        let right_card = Card::new(t(cat.label()))
            .focused(right_focused)
            .render(f, right_area);
        let r = right_card.inner;
        if r.width < 12 || r.height < 2 {
            return;
        }

        let items = self.settings_items_for(cat);
        let sel_idx = self.settings_cursor.min(items.len().saturating_sub(1));
        let lw = (r.width as usize * 45 / 100).clamp(14, 30);
        let max_rows = if cat == SettingsCategory::Appearance {
            r.height.saturating_sub(7).max(1) as usize
        } else {
            r.height.saturating_sub(2).max(1) as usize
        };
        let scroll = sel_idx
            .saturating_sub(max_rows / 2)
            .min(items.len().saturating_sub(max_rows));
        self.settings_scroll.set(scroll);

        let sel_bg = pal.bg(Role::SelSubtle);

        for (offset, &item) in items.iter().skip(scroll).take(max_rows).enumerate() {
            let idx = scroll + offset;
            let y = r.y + offset as u16;
            let row_rect = Rect::new(r.x, y, r.width, 1);
            let is_sel = idx == sel_idx && right_focused;
            if is_sel {
                f.render_widget(
                    Paragraph::new(" ".repeat(r.width as usize)).style(sel_bg),
                    row_rect,
                );
            }
            let (label, value, is_swatch, editable) = self.format_setting_row(item);
            let lbl_st = if is_sel {
                sel_bg.patch(pal.fg(Role::Text)).add_modifier(Modifier::BOLD)
            } else {
                pal.fg(Role::TextMuted)
            };
            let val_st = if is_sel {
                sel_bg.patch(pal.fg(Role::Text)).add_modifier(Modifier::BOLD)
            } else {
                pal.fg(Role::Text)
            };
            let faint_st = if is_sel {
                sel_bg.patch(pal.fg(Role::TextFaint))
            } else {
                pal.fg(Role::TextFaint)
            };

            let mut spans = vec![
                Span::styled(format!(" {}", text::fit_column(&label, lw)), lbl_st),
                Span::styled(" ", if is_sel { sel_bg } else { Style::default() }),
            ];
            if editable {
                spans.push(Span::styled("‹ ", faint_st));
            }
            if is_swatch {
                spans.push(Span::styled(
                    "■ ",
                    if is_sel {
                        sel_bg.patch(pal.fg(Role::Accent))
                    } else {
                        pal.fg(Role::Accent)
                    },
                ));
            }
            let val_budget = (r.width as usize).saturating_sub(lw + 8);
            spans.push(Span::styled(
                text::truncate_cells(&value, val_budget, g.ellipsis),
                val_st,
            ));
            if editable {
                spans.push(Span::styled(" ›", faint_st));
            }
            f.render_widget(Paragraph::new(Line::from(spans)), row_rect);
            self.hit(row_rect, Target::SettingsRow(idx));
        }

        // Live Appearance preview per DESIGN.md §7.1 & mockup!
        if cat == SettingsCategory::Appearance {
            let preview_y = r.y + items.len().min(max_rows) as u16 + 1;
            if preview_y + 4 <= r.bottom() {
                let x0 = r.x + 1;
                let w = r.width.saturating_sub(2);
                f.render_widget(
                    Paragraph::new(Span::styled(
                        t("Preview"),
                        pal.fg(Role::TextFaint).add_modifier(Modifier::BOLD),
                    )),
                    Rect::new(x0, preview_y, w, 1),
                );
                f.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(format!("{} ", g.running), pal.fg(Role::Success)),
                        Span::styled(format!("{}  ", t("Running")), pal.fg(Role::Text)),
                        Span::styled(format!("{} ", g.starting), pal.fg(Role::Warning)),
                        Span::styled(format!("{}  ", t("Starting")), pal.fg(Role::Text)),
                        Span::styled(format!("{} ", g.fail), pal.fg(Role::Danger)),
                        Span::styled(format!("{}  ", t("Error")), pal.fg(Role::Text)),
                        Span::styled(format!("{} 1.2M/s ", g.up), pal.fg(Role::Upload)),
                        Span::styled(format!("{} 8.4M/s", g.down), pal.fg(Role::Download)),
                    ])),
                    Rect::new(x0, preview_y + 1, w, 1),
                );
                f.render_widget(
                    Paragraph::new(Line::from(vec![
                        latency_span(Some(48), false, false, ""),
                        Span::raw("  "),
                        latency_span(Some(312), false, false, ""),
                        Span::raw("  "),
                        Span::styled(format_latency(1240), pal.fg(Role::Slow)),
                        Span::raw("  "),
                        latency_span(None, true, false, ""),
                        Span::raw("  "),
                        protocol_badge("vless-reality"),
                        Span::raw("  "),
                        protocol_badge("hysteria2"),
                        Span::raw("  "),
                        protocol_badge("trojan"),
                    ])),
                    Rect::new(x0, preview_y + 2, w, 1),
                );
                f.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            format!(" {} ", t("Selected")),
                            pal.style(Role::OnAccent, Role::AccentBg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::raw("  "),
                        Span::styled(format!(" {} ", t("Inactive")), pal.bg(Role::SelSubtle)),
                        Span::raw("  "),
                        Span::styled(
                            format!(" {} ", t("Match")),
                            pal.style(Role::OnToneDark, Role::Match),
                        ),
                    ])),
                    Rect::new(x0, preview_y + 3, w, 1),
                );
            }
        } else if let Some(&SettingItem::Field(field)) = items.get(sel_idx) {
            if r.height >= 4 {
                f.render_widget(
                    Paragraph::new(Span::styled(
                        format!(
                            " {}",
                            text::truncate_cells(
                                t(field.description()),
                                r.width.saturating_sub(2) as usize,
                                g.ellipsis
                            )
                        ),
                        pal.fg(Role::TextFaint),
                    )),
                    Rect::new(r.x, r.bottom() - 1, r.width, 1),
                );
            }
        }
        draw_vdivider(f, area, div_x);
    }

    fn format_setting_row(&self, item: SettingItem) -> (String, String, bool, bool) {
        let g = tokens::glyphs();
        match item {
            SettingItem::Field(field) => {
                if self.is_direct_core()
                    && matches!(
                        field,
                        Field::StartupRegistration | Field::SilentStartup
                    )
                {
                    return (
                        t(field.label()).to_owned(),
                        t("Requires the manager").to_owned(),
                        false,
                        false,
                    );
                }
                let swatch = field == Field::Accent;
                let value = match field {
                    Field::Theme => t(self.preferences.theme.label()).to_owned(),
                    Field::Density => t(self.preferences.density.label()).to_owned(),
                    Field::NavStyle => t(self.preferences.nav_style.label()).to_owned(),
                    Field::StartPage => t(self.preferences.start_page.label()).to_owned(),
                    Field::Language => match self.preferences.language {
                        LanguageChoice::System => t("System").to_owned(),
                        LanguageChoice::English => "English".to_owned(),
                        LanguageChoice::Simplified => "简体中文".to_owned(),
                        LanguageChoice::Traditional => "繁體中文".to_owned(),
                    },
                    Field::Accent => {
                        let idx = Accent::ALL
                            .iter()
                            .position(|&a| a == self.preferences.accent)
                            .unwrap_or(0);
                        t(Field::Accent.choices()[idx]).to_owned()
                    }
                    Field::Colors => {
                        let idx = match self.preferences.colors {
                            ColorDepth::Auto => 0,
                            ColorDepth::TrueColor => 1,
                            ColorDepth::Ansi256 => 2,
                            ColorDepth::Ansi16 => 3,
                            ColorDepth::Monochrome => 4,
                        };
                        t(Field::Colors.choices()[idx]).to_owned()
                    }
                    Field::Terminal => self.preferences.terminal.clone(),
                    _ => field.value_label(&self.preferences),
                };
                let _ = (ThemeId::Auto, Density::Auto, NavStyle::Auto, StartPage::Overview);
                (t(field.label()).to_owned(), value, swatch, true)
            }
            SettingItem::LayoutCard(mid) => {
                let on = self
                    .preferences
                    .layout
                    .is_module_visible(PageId::Overview, mid);
                (
                    format!("{} · {}", t("Overview cards"), t(mid.title_key())),
                    if on { g.ok.to_owned() } else { g.dash.to_owned() },
                    false,
                    true,
                )
            }
            SettingItem::LayoutPage(pid) => {
                let on = self
                    .preferences
                    .layout
                    .page(pid)
                    .is_some_and(|p| p.visible);
                (
                    format!("{} · {}", t("Pages"), t(pid.title_key())),
                    if on { g.ok.to_owned() } else { g.dash.to_owned() },
                    false,
                    true,
                )
            }
            SettingItem::LayoutReset => (
                t("Reset layout").to_owned(),
                t("Restore default").to_owned(),
                false,
                true,
            ),
            SettingItem::ReadOnly(kind) => match kind {
                "external_editor" => (
                    t("External editor").to_owned(),
                    std::env::var("VISUAL")
                        .or_else(|_| std::env::var("EDITOR"))
                        .unwrap_or_else(|_| "$EDITOR".into()),
                    false,
                    false,
                ),
                "state_dir" => (
                    t("State directory").to_owned(),
                    self.state_dir.display().to_string(),
                    false,
                    false,
                ),
                "socket_check" => {
                    let (bytes, max, ok) = socket_path_byte_check(&self.state_dir);
                    (
                        t("Socket path budget").to_owned(),
                        format!("{bytes} / {max} B {}", if ok { g.ok } else { g.warn }),
                        false,
                        false,
                    )
                }
                "audit_count" => (
                    t("Audit trail entries").to_owned(),
                    self.audit_trail.len().to_string(),
                    false,
                    false,
                ),
                "version" => (
                    t("Version").to_owned(),
                    format!("astra-tui v{}", env!("CARGO_PKG_VERSION")),
                    false,
                    false,
                ),
                "ipc" => (
                    "IPC API".to_owned(),
                    format!("management v{}", astra_ipc::management::v2::VERSION),
                    false,
                    false,
                ),
                _ => (
                    t("License").to_owned(),
                    "Astra Proxy Suite".to_owned(),
                    false,
                    false,
                ),
            },
        }
    }
}
