//! Shared frame matching the GUI: status bar, page bar, hint line and command palette.
//! Every page except Profiles follows the active profile, the selected proxy instance.
use super::dashboard::{Target, BLUE, MUTED};
use super::*;

use ratatui::{layout::Rect, style::Modifier};

pub use crate::client::navigation::{
    ACTIVITY, CONNECTIONS, DNS, DOCTOR, HOME, LOGS, NODES, OVERVIEW, PROFILES, PROXIES, RULES,
    SETTINGS,
};

pub(super) fn page_tab_name(id: crate::client::layout::PageId) -> &'static str {
    use crate::client::layout::PageId;
    match id {
        PageId::Home => "概览",
        PageId::Proxies => "节点",
        PageId::Activity => "活动",
        PageId::Rules => "规则",
        PageId::Doctor => "诊断",
        PageId::Profiles => "配置档",
        PageId::Settings => "设置",
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) enum PaletteFocus {
    #[default]
    Search,
    List,
}

#[derive(Clone)]
pub(super) struct Palette {
    pub(super) query: String,
    pub(super) cursor: usize,
    pub(super) selected: usize,
    pub(super) focus: PaletteFocus,
    pub(super) viewport_height: std::cell::Cell<u16>,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            query: String::new(),
            cursor: 0,
            selected: 0,
            focus: PaletteFocus::Search,
            viewport_height: std::cell::Cell::new(1),
        }
    }
}

impl Palette {
    fn byte(&self) -> usize {
        self.query
            .char_indices()
            .nth(self.cursor)
            .map_or(self.query.len(), |(index, _)| index)
    }

    pub(super) fn insert(&mut self, text: &str) {
        self.focus = PaletteFocus::Search;
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        self.query.insert_str(self.byte(), &text);
        self.cursor += text.chars().count();
        self.selected = 0;
    }
}

use crate::client::palette::Entry;

pub use crate::client::format::duration;

impl Ui {
    fn palette_entries_in(&self, language: crate::i18n::Language) -> Vec<Entry> {
        self.client.palette_entries_in(language)
    }

    fn palette_matches(&self) -> Vec<Entry> {
        use crate::client::i18n::{language, Language};
        let query = self.palette.as_ref().map_or("", |p| p.query.as_str());
        let current = language();
        let entries = self.palette_entries_in(current);
        if query.trim().is_empty() {
            return entries;
        }
        let english_entries = self.palette_entries_in(Language::English);
        crate::client::palette::filter_and_rank_entries(entries, english_entries, current, query)
    }

    pub(super) fn command_help(&self) -> String {
        let mut text = commands::help();
        text.push_str(&format!(
            "\n{}\n",
            t("Page and profile actions · F2 / Ctrl-K opens these commands")
        ));
        for entry in self
            .palette_entries_in(crate::i18n::language())
            .into_iter()
            .filter(|entry| entry.scope != "General")
        {
            text.push_str(&format!(
                "{}  {}{}\n",
                entry.key,
                entry.label,
                entry
                    .unavailable
                    .map(|reason| format!(" ({})", t(reason)))
                    .unwrap_or_default()
            ));
        }
        if self.tui_viewer.is_some()
            || (self.page == ACTIVITY
                && self.activity.subview == crate::client::activity::ActivitySubview::Logs
                && self.viewer.is_some())
        {
            text.push('\n');
            text.push_str(t(logs::KEY_HELP));
            text.push('\n');
        }
        text
    }

    pub(super) fn visible_main_pages(&self) -> Vec<crate::client::layout::PageId> {
        self.preferences
            .layout
            .visible_pages()
            .into_iter()
            .filter(|&p| p != crate::client::layout::PageId::Settings)
            .collect()
    }

    pub(super) fn palette_run(&mut self, index: usize) -> Input {
        let Some(entry) = self.palette_matches().into_iter().nth(index) else {
            return Input::Idle;
        };
        if entry.unavailable.is_some() {
            return self.client.run_palette_entry(entry);
        }
        self.palette = None;
        self.focus = Default::default();
        let prev_page = self.page;
        let input = match self.client.run_palette_entry(entry) {
            Input::Frontend(id) => self.run_command(id),
            input => input,
        };
        if prev_page != self.page && self.page == SETTINGS {
            self.previous_page = prev_page;
        }
        if prev_page != self.page {
            self.rule_sim_focus = false;
            self.sync_overview_cursor(None);
        }
        input
    }

    /// Page switching is allowed whenever no dialog, editor or text input owns the keyboard.
    pub(super) fn can_switch_page(&self) -> bool {
        !self.text_input_active()
            && self.editor.is_none()
            && self.prompt.is_none()
            && !self.wizard.open
            && !self.proxies.chain_editor.open
            && !self.persistent_rollback.picker_open
            && self.overlays.diagnostics.is_none()
            && self.overlays.explanation.is_none()
            && self.help_scroll.is_none()
            && self.palette.is_none()
            && self.overlays.monitor.is_none()
    }

    /// Keys shared by every page; `None` lets the page handle the key.
    pub(super) fn page_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Char('/') && !control && !key.modifiers.contains(KeyModifiers::ALT)
        {
            match self.page {
                PROXIES => {
                    if self.proxies.subview == crate::client::proxies::ProxiesSubview::Sources {
                        return Some(self.node_search());
                    }
                    self.proxies.filtering = true;
                    return Some(Input::Idle);
                }
                PROFILES => {
                    self.profiles.filtering = true;
                    return Some(Input::Idle);
                }
                RULES => {
                    if self.rules.subview == crate::client::rules::RulesSubview::Toml {
                        return Some(self.rule_search());
                    }
                    self.rule_sim_focus = true;
                    return Some(Input::Idle);
                }
                ACTIVITY => {
                    match self.activity.subview {
                        crate::client::activity::ActivitySubview::Connections => {
                            self.live_state.connection_filtering = true;
                        }
                        crate::client::activity::ActivitySubview::Dns => {
                            self.dns_state.filtering = true;
                        }
                        crate::client::activity::ActivitySubview::Logs => {
                            if let Some(viewer) = self.viewer.as_mut() {
                                let cmd = viewer.key(key);
                                return Some(self.client.log_command(cmd));
                            }
                        }
                    }
                    return Some(Input::Idle);
                }
                _ => {}
            }
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        if let KeyCode::Char(c @ '1'..='6') = key.code {
            return Some(self.navigate_number_key(c as usize - '1' as usize));
        }
        if key.code == KeyCode::Char(',') {
            return Some(self.navigate_top_page(crate::client::layout::PageId::Settings));
        }
        if self.viewer.is_some()
            && self.page == ACTIVITY
            && self.activity.subview == crate::client::activity::ActivitySubview::Logs
        {
            return None;
        }
        match self.page {
            HOME => self.home_key(key),
            PROXIES => self.proxies_key(key),
            ACTIVITY => self.activity_key(key),
            RULES => self.rules_key(key),
            DOCTOR => self.doctor_key(key),
            PROFILES => None,
            SETTINGS => None,
            _ => None,
        }
    }

    /// `[` / `]` / `w` and page numbers while a log is open on the Activity Logs subview.
    pub(super) fn viewer_page_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        if self.page != ACTIVITY
            || self.activity.subview != crate::client::activity::ActivitySubview::Logs
            || !self.viewer.as_ref().is_some_and(logs::Viewer::browsing)
            || key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        match key.code {
            KeyCode::Char('[') => Some(self.client.cycle_visible_activity_subview(-1)),
            KeyCode::Char(']') | KeyCode::Char('w') => {
                Some(self.client.cycle_visible_activity_subview(1))
            }
            KeyCode::Char('L') => {
                if let Some(viewer) = self.viewer.as_mut() {
                    let mut k = key;
                    k.code = KeyCode::Char('v');
                    let cmd = viewer.key(k);
                    return Some(self.client.log_command(cmd));
                }
                None
            }
            KeyCode::Char(c @ '1'..='6') => {
                Some(self.navigate_number_key(c as usize - '1' as usize))
            }
            KeyCode::Char(',') => {
                Some(self.navigate_top_page(crate::client::layout::PageId::Settings))
            }
            _ => None,
        }
    }

    pub(super) fn palette_key(&mut self, key: event::KeyEvent) -> Input {
        let count = self.palette_matches().len();
        let palette = self.palette.as_mut().unwrap();
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            palette.focus = match palette.focus {
                PaletteFocus::Search => PaletteFocus::List,
                PaletteFocus::List => PaletteFocus::Search,
            };
            return Input::Idle;
        }
        let page_size = usize::from(palette.viewport_height.get().max(1));
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        let list_mode = palette.focus == PaletteFocus::List;
        match key.code {
            KeyCode::Esc => self.palette = None,
            KeyCode::Char('k') if ctrl => self.palette = None,
            KeyCode::Down => palette.selected = (palette.selected + 1).min(count.saturating_sub(1)),
            KeyCode::Char('j') if list_mode && key.modifiers.is_empty() => {
                palette.selected = (palette.selected + 1).min(count.saturating_sub(1))
            }
            KeyCode::Up => palette.selected = palette.selected.saturating_sub(1),
            KeyCode::Char('k') if list_mode && key.modifiers.is_empty() => {
                palette.selected = palette.selected.saturating_sub(1)
            }
            KeyCode::PageDown => {
                palette.selected = (palette.selected + page_size).min(count.saturating_sub(1))
            }
            KeyCode::Char('d') if ctrl => {
                palette.selected = (palette.selected + page_size).min(count.saturating_sub(1))
            }
            KeyCode::PageUp => palette.selected = palette.selected.saturating_sub(page_size),
            KeyCode::Char('u') if ctrl && list_mode => {
                palette.selected = palette.selected.saturating_sub(page_size)
            }
            KeyCode::Home if palette.focus == PaletteFocus::List => palette.selected = 0,
            KeyCode::End if palette.focus == PaletteFocus::List => {
                palette.selected = count.saturating_sub(1)
            }
            KeyCode::Char('G') if list_mode => palette.selected = count.saturating_sub(1),
            KeyCode::Left if palette.focus == PaletteFocus::Search => {
                palette.cursor = palette.cursor.saturating_sub(1)
            }
            KeyCode::Right if palette.focus == PaletteFocus::Search => {
                palette.cursor = (palette.cursor + 1).min(palette.query.chars().count())
            }
            KeyCode::Home => palette.cursor = 0,
            KeyCode::End => palette.cursor = palette.query.chars().count(),
            KeyCode::Backspace if palette.focus == PaletteFocus::Search && palette.cursor > 0 => {
                palette.cursor -= 1;
                palette.query.remove(palette.byte());
                palette.selected = 0;
            }
            KeyCode::Delete
                if palette.focus == PaletteFocus::Search
                    && palette.cursor < palette.query.chars().count() =>
            {
                palette.query.remove(palette.byte());
                palette.selected = 0;
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                palette.query.clear();
                palette.cursor = 0;
                palette.selected = 0;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                palette.insert(&c.to_string());
            }
            KeyCode::Enter => {
                let index = palette.selected;
                return self.palette_run(index);
            }
            _ => {}
        }
        Input::Idle
    }

    /// Top header, navigation tabs, content area, contextual hints, and bottom toast/status line.
    pub(super) fn render_frame(&self, f: &mut Frame<'_>) -> Rect {
        let area = f.area();
        let rows = Layout::vertical([
            Constraint::Length(1), // Top border header: ╭─ Astra Client ─── ● <ActiveProfile> │ <State> ─╮
            Constraint::Length(1), // Nav tabs: 1:概览  2:节点 ... ,:设置  ?:帮助
            Constraint::Length(1), // Separator: ├────────────────────────┤
            Constraint::Min(0),    // Main content
            Constraint::Length(1), // Contextual hints / DryRun impact bar
            Constraint::Length(1), // Bottom Toast / status line (rendered by render_background)
        ])
        .split(area);
        self.render_status_bar(f, rows[0]);
        self.render_page_bar(f, rows[1]);
        if rows[2].width > 0 && rows[2].height > 0 {
            let line = if rows[2].width >= 2 {
                format!("├{}┤", "─".repeat(rows[2].width as usize - 2))
            } else {
                "─".repeat(rows[2].width as usize)
            };
            f.render_widget(
                Paragraph::new(Span::styled(line, crate::kit::theme::separator())),
                rows[2],
            );
        }
        let (content, hint) = (rows[3], rows[4]);
        if self.page == RULES && self.rules.dry_run.outcome.is_some() {
            self.render_rules_impact_bar(f, hint);
        } else {
            let global = Line::from(crate::theme::key_hints(t(":命令面板  ?:帮助")));
            let global_width = global.width() as u16;
            let hints = if hint.width >= global_width + 20 {
                f.render_widget(
                    Paragraph::new(global),
                    Rect::new(
                        hint.right() - global_width,
                        hint.y,
                        global_width,
                        hint.height,
                    ),
                );
                Rect::new(hint.x, hint.y, hint.width - global_width - 2, hint.height)
            } else {
                hint
            };
            let chip = [
                Span::styled("[", crate::kit::theme::separator()),
                Span::styled(self.focus_label(), crate::kit::theme::label()),
                Span::styled("]", crate::kit::theme::separator()),
                Span::raw(" "),
            ];
            let chip_width: usize = chip.iter().map(Span::width).sum();
            let switch_label = if crate::i18n::language() == crate::i18n::Language::English {
                "Tab / h / l switch pane"
            } else {
                "Tab / h / l 切换分栏"
            };
            let page_hints = format!("{switch_label} · {}", self.hint().trim_start());
            let mut spans = Vec::new();
            if (hints.width as usize) > chip_width {
                spans.extend(chip);
                let remaining = (hints.width as usize).saturating_sub(chip_width);
                spans.extend(crate::theme::key_hints_fit(
                    &page_hints,
                    remaining,
                    t("? 更多"),
                ));
            } else {
                spans.extend(crate::theme::key_hints_fit(
                    &page_hints,
                    hints.width as usize,
                    t("? 更多"),
                ));
            }
            f.render_widget(Paragraph::new(Line::from(spans)), hints);
        }
        content
    }

    fn render_rules_impact_bar(&self, f: &mut Frame<'_>, area: Rect) {
        use astra_ipc::management::v2::EffectKind;
        let Some(outcome) = &self.rules.dry_run.outcome else {
            return;
        };
        let (tone_color, summary) = match outcome.effect {
            EffectKind::Applied => (
                Color::Green,
                "变更影响评估: 保存后立即热重载 · 无需重启 Core · 0 连接中断".to_owned(),
            ),
            EffectKind::NextStart => (
                Color::Yellow,
                "变更影响评估: 需要重启 Core 后生效".to_owned(),
            ),
            EffectKind::Rejected => (
                Color::Red,
                format!("变更校验失败: {}", outcome.message),
            ),
        };
        let right = Line::from(crate::theme::key_hints("Ctrl-S 保存  Ctrl-Z 还原"));
        let right_w = right.width() as u16;
        let left_w = area.width.saturating_sub(right_w + 1);
        let text = crate::kit::text::truncate_cells(&format!(" {summary}"), left_w as usize, "…");
        f.render_widget(
            Paragraph::new(Span::styled(text, Style::default().fg(tone_color))),
            Rect::new(area.x, area.y, left_w, 1),
        );
        if area.width > right_w {
            f.render_widget(
                Paragraph::new(right),
                Rect::new(area.right() - right_w, area.y, right_w, 1),
            );
        }
    }

    /// Top header: `╭─ Astra Client ─── ● <ActiveProfile> │ <RunningState / ↑Rate ↓Rate> ─╮`
    fn render_status_bar(&self, f: &mut Frame<'_>, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let dark = crate::kit::theme::separator();
        let left_brand = vec![
            Span::styled("╭─ ", dark),
            Span::styled("Astra Client", bold.fg(BLUE)),
            Span::styled(" ", dark),
        ];

        let mut right: Vec<Span<'static>> = Vec::new();
        if let Some(row) = self.active_core() {
            let failed = row.state.starts_with("Exited")
                || row.state.starts_with("Unresponsive")
                || row.state.starts_with("Failed");
            let (dot, color, state_label) = if failed {
                ("●", Color::Red, t("Failed"))
            } else if row.pid.is_some() {
                ("●", Color::Green, "运行中")
            } else {
                ("○", MUTED, "已停止")
            };
            right.push(Span::raw(" "));
            right.push(Span::styled(format!("{dot} "), Style::default().fg(color)));
            right.push(Span::styled(row.instance.name.clone(), bold));
            right.push(Span::styled(" │ ", dark));

            // Contextual status badge on the right of the header.
            if self.page == DOCTOR && self.doctor.is_incomplete() {
                right.push(Span::styled(
                    "⚠ 检测未完整执行",
                    Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                ));
            } else if self.page == RULES && self.rule_editor.as_ref().is_some_and(Editor::is_dirty)
            {
                right.push(Span::styled("1 项未保存", Style::default().fg(Color::Yellow)));
            } else if self.page == PROFILES {
                right.push(Span::styled(
                    format!("共 {} 项", self.rows().len()),
                    Style::default().fg(MUTED),
                ));
            } else if self.page == SETTINGS {
                right.push(Span::styled(
                    format!("v{}", env!("CARGO_PKG_VERSION")),
                    Style::default().fg(MUTED),
                ));
            } else if !self.runtime.error.is_empty() {
                let text = if self.live_state.frozen.is_some() {
                    format!("{} · {}", t("RECONNECTING"), t("PAUSED"))
                } else {
                    t("RECONNECTING").into()
                };
                right.push(Span::styled(text, Style::default().fg(Color::Yellow)));
            } else if !self.runtime.manager_error.is_empty() {
                let text = if self.runtime_rates_available() && area.width >= 90 {
                    let up = live::rate_value(Some(self.runtime.rates[0]), true);
                    let down = live::rate_value(Some(self.runtime.rates[1]), true);
                    format!("管理重连中 · ↑{} ↓{}", up.trim(), down.trim())
                } else {
                    "管理重连中".into()
                };
                right.push(Span::styled(text, Style::default().fg(Color::Yellow)));
            } else if self.live_state.frozen.is_some() {
                right.push(Span::styled(
                    format!("{state_label} · {}", t("PAUSED")),
                    Style::default().fg(Color::Yellow),
                ));
            } else if self.runtime_rates_available() && area.width >= 90 {
                let up = live::rate_value(Some(self.runtime.rates[0]), true);
                let down = live::rate_value(Some(self.runtime.rates[1]), true);
                right.push(Span::styled(
                    format!("{state_label} · ↑{} ↓{}", up.trim(), down.trim()),
                    Style::default().fg(color),
                ));
            } else {
                right.push(Span::styled(state_label.to_owned(), Style::default().fg(color)));
            }
            right.push(Span::styled(" ─╮", dark));
        } else {
            right.push(Span::styled(" ○ 无配置档 ─╮", Style::default().fg(MUTED)));
        }

        let left_w: usize = left_brand.iter().map(Span::width).sum();
        let right_w: usize = right.iter().map(Span::width).sum();
        let fill = (area.width as usize).saturating_sub(left_w + right_w);
        let mut spans = left_brand;
        if fill > 0 {
            spans.push(Span::styled("─".repeat(fill), dark));
        }
        spans.extend(right);
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn render_page_bar(&self, f: &mut Frame<'_>, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let help_label = " ?:帮助 ";
        let help_w = crate::kit::text::width(help_label) as u16;
        let settings_label = if self.page == SETTINGS {
            "[,:设置]"
        } else {
            " ,:设置 "
        };
        let settings_w = crate::kit::text::width(settings_label) as u16;
        let show_right = area.width >= help_w + settings_w + 16;
        let left_limit = if show_right {
            area.right().saturating_sub(help_w + settings_w + 2)
        } else {
            area.right()
        };

        let main_pages = self.visible_main_pages();
        let active_top = self.client.top_page();
        let mut x = area.x + 1;
        let full_width: usize = main_pages
            .iter()
            .enumerate()
            .map(|(idx, &page_id)| {
                let title = format!("{}:{}", idx + 1, page_tab_name(page_id));
                let text = if page_id == active_top {
                    format!("[{title}]")
                } else {
                    format!(" {title} ")
                };
                crate::kit::text::width(&text) + 1
            })
            .sum();
        let use_compact = full_width + 2 > left_limit.saturating_sub(area.x) as usize;
        for (idx, page_id) in main_pages.into_iter().enumerate() {
            if x >= left_limit {
                break;
            }
            let title = format!("{}:{}", idx + 1, page_tab_name(page_id));
            let is_active = page_id == active_top;
            let label = if !use_compact {
                if is_active {
                    format!("[{title}]")
                } else {
                    format!(" {title} ")
                }
            } else if is_active {
                format!("[{title}]")
            } else {
                format!(" {} ", idx + 1)
            };
            let width = crate::kit::text::width(&label) as u16;
            let rect = Rect::new(x, area.y, width, 1).intersection(area);
            f.render_widget(
                Paragraph::new(label).style(crate::kit::theme::tab(is_active)),
                rect,
            );
            self.hit(rect, Target::TopPage(page_id));
            x = x.saturating_add(width + 1);
        }
        if show_right {
            let settings_rect = Rect::new(
                area.right().saturating_sub(help_w + settings_w + 1),
                area.y,
                settings_w,
                1,
            );
            f.render_widget(
                Paragraph::new(settings_label).style(crate::kit::theme::tab(self.page == SETTINGS)),
                settings_rect,
            );
            self.hit(
                settings_rect,
                Target::TopPage(crate::client::layout::PageId::Settings),
            );

            let help_rect = Rect::new(area.right().saturating_sub(help_w), area.y, help_w, 1);
            f.render_widget(
                Paragraph::new(help_label).style(crate::kit::theme::tab(self.help_scroll.is_some())),
                help_rect,
            );
        }
    }

    fn hint(&self) -> String {
        if let Some(prompt) = self.prompt.as_ref().filter(|p| p.confirmation()) {
            return format!(" {}", Self::confirm_footer(prompt));
        }
        let text = if self.palette.is_some() {
            "↑↓选择  Enter执行  Esc关闭  输入过滤"
        } else if self.prompt.as_ref().is_some_and(Prompt::allows_multiline_input) {
            "Enter确认  Shift/Alt+Enter换行  Esc取消  Ctrl-U清空"
        } else if self.prompt.is_some() {
            "Enter确认  Esc取消  Ctrl-U清空"
        } else if self.editor.is_some() {
            "Enter编辑  Space切换  c连接/断开  Ctrl-S保存  Ctrl-Z/Y撤销  Esc返回"
        } else if self.viewer.is_some() {
            "[ / ]或w切换  /搜索  f过滤  L日志级  Space暂停  Esc关闭"
        } else {
            match self.page {
                HOME => "↑↓/jk移动  c连接/断开  Space切换入站项  p双出口探测  m切换模式  u撤销",
                PROXIES => "w切换节点/订阅源  Enter选用节点  t单节点测速  T整组测速  s排序  U更新订阅  E链式编排",
                ACTIVITY => "[/]或w切换连接/DNS/日志  /过滤  Space暂停  m维度  p代理  o直连  b拦截  x断开  e定位规则",
                RULES => "e切换结构/TOML/Diff  n新增  d删除  J/K调优先级  H历史回滚  Ctrl-S保存  Ctrl-E外部编辑",
                DOCTOR => "Enter应用修复  x忽略此项  d展开详情  r重检  a切换A/B对照  Ctrl-Z回滚配置",
                PROFILES => "Enter平滑切换并激活  n新建引导  i导入  y克隆  a自启  F接管异常  d移除",
                SETTINGS => "Enter修改当前项  K清理诊断锁  q仅退出界面  Q停止服务并退出  Esc返回",
                _ => "↑↓/jk移动  Tab/hl切换分栏  :命令面板",
            }
        };
        format!(" {text}")
    }

    pub(super) fn render_palette(&self, f: &mut Frame<'_>) {
        let Some(palette) = &self.palette else {
            return;
        };
        let entries = self.palette_matches();
        let area = f.area();
        let content_height = (entries.len() as u16 + 2).clamp(4, 20);
        let popup = crate::kit::layout::popup(
            area,
            72,
            content_height,
            crate::kit::layout::Anchor::UpperThird,
        );
        crate::kit::layout::clear_popup(f, popup);
        let mut bottom_spans = vec![Span::raw(" ")];
        bottom_spans.extend(crate::theme::key_hints_fit(
            t("↑↓ select · Enter run · Tab list · Esc close"),
            popup.width.saturating_sub(4) as usize,
            t("F1 more"),
        ));
        bottom_spans.push(Span::raw(" "));
        let inner = crate::kit::Panel::new(format!(" {} · {} ", t("Commands"), entries.len()))
            .focused(true)
            .hints(Line::from(bottom_spans))
            .render(f, popup);
        let rows = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .split(inner);
        palette.viewport_height.set(rows[2].height);
        let cursor = palette.byte();
        f.render_widget(
            Paragraph::new(format!(
                "› {}{}{}",
                &palette.query[..cursor],
                if palette.focus == PaletteFocus::Search {
                    "▏"
                } else {
                    ""
                },
                &palette.query[cursor..]
            ))
            .style(if palette.focus == PaletteFocus::Search {
                Style::default().fg(crate::kit::theme::FOCUS)
            } else {
                Style::default()
            }),
            rows[0],
        );
        let show_columns = inner.width >= 40;
        let content_width = rows[2].width.saturating_sub(2) as usize;
        let scope_width = if show_columns { 9 } else { 0 };
        let key_width = if show_columns {
            let max_key = entries
                .iter()
                .map(|e| crate::kit::text::width(e.key))
                .max()
                .unwrap_or(0);
            if max_key > 0 {
                max_key.max(crate::kit::text::width(t("Key"))).min(18)
            } else {
                0
            }
        } else {
            0
        };
        let label_width =
            content_width.saturating_sub(scope_width + key_width + usize::from(key_width > 0));
        let items: Vec<_> = entries
            .iter()
            .map(|e| {
                let style = if e.unavailable.is_some() {
                    Style::default().fg(crate::kit::theme::FAINT)
                } else {
                    Style::default()
                };
                let mut label = e.label.clone();
                if let Some(reason) = e.unavailable {
                    label = format!("{label} · {}", t(reason));
                }
                let fitted_label = palette_column(&label, label_width);
                let mut row_spans = Vec::new();
                if scope_width > 0 {
                    row_spans.push(Span::styled(
                        palette_column(t(e.scope), scope_width),
                        crate::kit::theme::label(),
                    ));
                }
                row_spans.extend(highlight_query(&fitted_label, &palette.query, style));
                if key_width > 0 {
                    row_spans.push(Span::raw(" "));
                    row_spans.push(Span::styled(
                        palette_column(e.key, key_width),
                        Style::default().fg(crate::kit::theme::FOCUS),
                    ));
                }
                ListItem::new(Line::from(row_spans))
            })
            .collect();
        let empty = items.is_empty();
        if let Some(reason) = entries
            .get(palette.selected)
            .and_then(|entry| entry.unavailable)
        {
            f.render_widget(
                Paragraph::new(palette_column(t(reason), rows[1].width as usize))
                    .style(Style::default().fg(crate::kit::theme::Tone::Warning.color())),
                rows[1],
            );
        } else if show_columns && !empty {
            let mut header = vec![
                Span::raw("  "),
                Span::styled(
                    palette_column(t("Scope"), scope_width),
                    crate::kit::theme::label(),
                ),
                Span::styled(
                    palette_column(t("Command"), label_width),
                    crate::kit::theme::label(),
                ),
            ];
            if key_width > 0 {
                header.push(Span::raw(" "));
                header.push(Span::styled(
                    palette_column(t("Key"), key_width),
                    crate::kit::theme::label(),
                ));
            }
            f.render_widget(Paragraph::new(Line::from(header)), rows[1]);
        }
        let mut state = ListState::default().with_selected(
            (!empty).then_some(palette.selected.min(entries.len().saturating_sub(1))),
        );
        let geometry = crate::kit::SelectableList::render(
            f,
            List::new(items)
                .highlight_style(crate::theme::selected())
                .highlight_symbol(if palette.focus == PaletteFocus::List {
                    "› "
                } else {
                    "  "
                }),
            rows[2],
            rows[2],
            &mut state,
            entries.len(),
            1,
        );
        if empty {
            crate::kit::widgets::empty_state(
                f,
                rows[2],
                t("No matching command"),
                Some(t("Ctrl-U clear")),
            );
        }
        self.hits.borrow_mut().clear();
        self.hits.borrow_mut().bind_rows(&geometry, Target::Palette);
    }
}

/// Highlights every whitespace-separated query token in `text` while keeping total display width intact.
fn highlight_query(text: &str, query: &str, base: Style) -> Vec<Span<'static>> {
    let tokens: Vec<&str> = query.split_whitespace().collect();
    if tokens.is_empty() {
        return vec![Span::styled(text.to_owned(), base)];
    }
    let mut spans = vec![Span::styled(text.to_owned(), base)];
    for token in tokens {
        let mut next = Vec::with_capacity(spans.len());
        for span in spans {
            if span.style == base {
                next.extend(crate::theme::mark_matches(&span.content, token, base));
            } else {
                next.push(span);
            }
        }
        spans = next;
    }
    spans
}

/// Pad terminal columns rather than Unicode scalar count (Chinese scopes are double width).
fn palette_column(text: &str, width: usize) -> String {
    crate::kit::text::fit_column(text, width)
}

#[cfg(test)]
#[path = "../test/ui_shell_palette_layout_test.rs"]
mod palette_layout_tests;
