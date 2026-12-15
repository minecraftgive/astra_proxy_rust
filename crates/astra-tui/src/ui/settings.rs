//! Settings page: personal preferences shared by every window of this user.
//!
//! Preferences live in their own file next to the UI session, not in the
//! per-window session, so a change made in one window is what the next window
//! opens with. Every change applies immediately and is saved at once.
use super::dashboard::{Target, BLUE, MUTED};
use super::*;
use ratatui::{layout::Rect, style::Modifier};

mod program_info;
mod terminals;

/// Information and preferences share one viewport. Explicit scrolling lets a
/// short terminal inspect the header without changing a preference.
#[derive(Default)]
pub(super) struct View {
    offset: std::cell::Cell<usize>,
    height: std::cell::Cell<usize>,
    total: std::cell::Cell<usize>,
    follow_selection: std::cell::Cell<bool>,
    selected_visible: std::cell::Cell<bool>,
    layout_cursor: usize,
}

pub use crate::client::settings::*;

pub(super) const LAYOUT_CATEGORY_INDEX: usize = SETTINGS_CATEGORIES.len();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayoutEntry {
    Page(crate::client::layout::PageId),
    Module(crate::client::layout::PageId, crate::client::layout::ModuleId),
    Reset,
}

fn build_layout_sections(
    layout: &crate::client::layout::UiLayout,
) -> Vec<(&'static str, Vec<LayoutEntry>)> {
    use crate::client::layout::PageId;
    let pages = layout
        .pages
        .iter()
        .map(|p| LayoutEntry::Page(p.id))
        .collect();
    let mods_for = |pid: PageId| -> Vec<LayoutEntry> {
        layout
            .page(pid)
            .map(|p| {
                p.modules
                    .iter()
                    .map(|m| LayoutEntry::Module(pid, m.id))
                    .collect()
            })
            .unwrap_or_default()
    };
    vec![
        ("导航页面 (Pages)", pages),
        ("概览模块 (Home)", mods_for(PageId::Home)),
        ("活动子视图 (Activity)", mods_for(PageId::Activity)),
        ("节点模块 (Proxies)", mods_for(PageId::Proxies)),
        ("规则模块 (Rules)", mods_for(PageId::Rules)),
        ("诊断模块 (Doctor)", mods_for(PageId::Doctor)),
        ("配置档模块 (Profiles)", mods_for(PageId::Profiles)),
        ("布局操作 (Layout)", vec![LayoutEntry::Reset]),
    ]
}

fn flat_layout_entries(layout: &crate::client::layout::UiLayout) -> Vec<LayoutEntry> {
    build_layout_sections(layout)
        .into_iter()
        .flat_map(|(_, items)| items)
        .collect()
}
pub(super) trait AccentColor {
    fn color(self) -> Color;
}
impl AccentColor for Accent {
    /// Every accent keeps white text readable on top of it.
    fn color(self) -> Color {
        match self {
            Self::Indigo => BLUE,
            Self::Teal => Color::Rgb(15, 118, 110),
            Self::Green => Color::Rgb(21, 128, 61),
            Self::Violet => Color::Rgb(124, 58, 237),
            Self::Rose => Color::Rgb(190, 18, 60),
            Self::Amber => Color::Rgb(180, 83, 9),
        }
    }
}
impl Ui {
    pub(super) fn load_preferences(&mut self, path: PathBuf) {
        self.client.load_preferences(path);
        self.apply_preferences(None);
    }
    pub(super) fn change_preferences(&mut self, change: impl FnOnce(&mut Preferences)) -> bool {
        let previous = self.client.preferences.clone();
        let changed = self.client.change_preferences(change);
        self.apply_preferences(Some(&previous));
        changed
    }
    pub(super) fn apply_preferences(&mut self, previous: Option<&Preferences>) {
        let effects = effects(previous, &self.client.preferences);
        if let Some((accent, colors)) = effects.palette {
            self.set_palette(accent.color(), colors);
        }
        if let Some(motion) = effects.motion {
            self.motion.set(motion);
        }
        if let Some(mouse) = effects.mouse {
            self.mouse_request = Some(mouse);
        }
    }
    fn choose_setting(&mut self, field: Field, index: usize) {
        let previous = self.client.preferences.clone();
        self.client.choose_setting(field, index);
        self.apply_preferences(Some(&previous));
    }
    fn settings_field(&self) -> Field {
        ALL_FIELDS[self.settings_cursor.min(ALL_FIELDS.len() - 1)]
    }
    fn is_layout_category(&self) -> bool {
        self.settings_category == LAYOUT_CATEGORY_INDEX
    }
    fn activate_layout_entry(&mut self, entry: LayoutEntry) {
        match entry {
            LayoutEntry::Page(pid) => {
                self.change_preferences(|p| p.layout.toggle_page_visible(pid));
            }
            LayoutEntry::Module(pid, mid) => {
                self.change_preferences(|p| p.layout.toggle_module_visible(pid, mid));
            }
            LayoutEntry::Reset => {
                self.change_preferences(|p| p.layout.reset());
            }
        }
        self.settings_view.follow_selection.set(true);
    }
    fn reorder_layout_entry(&mut self, entry: LayoutEntry, delta: isize) {
        match entry {
            LayoutEntry::Page(pid) => {
                self.change_preferences(|p| p.layout.move_page(pid, delta));
            }
            LayoutEntry::Module(pid, mid) => {
                self.change_preferences(|p| p.layout.move_module(pid, mid, delta));
            }
            LayoutEntry::Reset => return,
        }
        let entries = flat_layout_entries(&self.client.preferences.layout);
        if let Some(pos) = entries.iter().position(|&e| e == entry) {
            self.settings_view.layout_cursor = pos;
        }
        self.settings_view.follow_selection.set(true);
    }
    fn layout_editor_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        let entries = flat_layout_entries(&self.client.preferences.layout);
        if entries.is_empty() {
            return Some(Input::Idle);
        }
        let max_idx = entries.len().saturating_sub(1);
        self.settings_view.layout_cursor = self.settings_view.layout_cursor.min(max_idx);
        let current = entries[self.settings_view.layout_cursor];

        let alt = key.modifiers == KeyModifiers::ALT;
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        if alt && key.code == KeyCode::Up {
            self.reorder_layout_entry(current, -1);
            return Some(Input::Idle);
        }
        if alt && key.code == KeyCode::Down {
            self.reorder_layout_entry(current, 1);
            return Some(Input::Idle);
        }
        if !(ctrl && matches!(key.code, KeyCode::Char('d' | 'u')))
            && key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.settings_view.layout_cursor =
                    self.settings_view.layout_cursor.saturating_sub(1);
                self.settings_view.follow_selection.set(true);
                Some(Input::Idle)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.settings_view.layout_cursor = (self.settings_view.layout_cursor + 1).min(max_idx);
                self.settings_view.follow_selection.set(true);
                Some(Input::Idle)
            }
            KeyCode::Home => {
                self.settings_view.layout_cursor = 0;
                self.settings_view.offset.set(0);
                self.settings_view.follow_selection.set(false);
                Some(Input::Idle)
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.settings_view.layout_cursor = max_idx;
                self.settings_view.follow_selection.set(true);
                Some(Input::Idle)
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                let step = self.settings_view.height.get().saturating_sub(1).max(1);
                self.move_settings_view(key.code == KeyCode::PageDown, step);
                Some(Input::Idle)
            }
            KeyCode::Char('u' | 'd') if ctrl => {
                let step = self.settings_view.height.get().saturating_sub(1).max(1);
                self.move_settings_view(key.code == KeyCode::Char('d'), step);
                Some(Input::Idle)
            }
            KeyCode::Char('[') => {
                self.reorder_layout_entry(current, -1);
                Some(Input::Idle)
            }
            KeyCode::Char(']') => {
                self.reorder_layout_entry(current, 1);
                Some(Input::Idle)
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                self.activate_layout_entry(current);
                Some(Input::Idle)
            }
            KeyCode::Char('R') | KeyCode::Backspace | KeyCode::Delete => {
                self.change_preferences(|p| p.layout.reset());
                self.settings_view.follow_selection.set(true);
                Some(Input::Idle)
            }
            _ => None,
        }
    }
    pub(super) fn click_setting(&mut self, row: usize, choice: Option<usize>) -> Input {
        self.focus = Default::default();
        self.settings_view.follow_selection.set(true);
        if self.is_layout_category() {
            let entries = flat_layout_entries(&self.client.preferences.layout);
            if !entries.is_empty() {
                let idx = row.min(entries.len() - 1);
                self.settings_view.layout_cursor = idx;
                self.activate_layout_entry(entries[idx]);
            }
            return Input::Idle;
        }
        self.settings_cursor = row.min(ALL_FIELDS.len() - 1);
        let field = self.settings_field();
        let current = self.setting_index(field);
        if field == Field::Terminal && choice.is_none() {
            self.open_terminal_picker();
            return Input::Idle;
        }
        let index = match field.range() {
            // The arrows either side of the value: 0 lowers it, anything else raises it.
            Some(range) => usize::from(range.nudge(current as u16, choice != Some(0), false)),
            None => choice.unwrap_or((current + 1) % self.setting_choice_count(field)),
        };
        self.choose_setting(field, index);
        Input::Idle
    }

    /// Settings keys; `None` lets page numbers, the palette and quit through.
    pub(super) fn settings_key(&mut self, key: event::KeyEvent) -> Option<Input> {
        if self.terminals.picker.is_some() {
            return self.terminal_picker_key(key);
        }
        if key.code == KeyCode::Char('K') && key.modifiers == KeyModifiers::SHIFT {
            return Some(self.client.clear_diagnostic_latch());
        }
        if key.code == KeyCode::Char('K') && key.modifiers.is_empty() {
            return Some(self.client.clear_diagnostic_latch());
        }
        if key.code == KeyCode::Esc && key.modifiers.is_empty() {
            let target = if self.previous_page == shell::SETTINGS {
                shell::HOME
            } else {
                self.previous_page
            };
            return Some(self.navigate(target));
        }
        if self.client.pane_focus == crate::client::navigation::PaneFocus::Left
            && key.modifiers.is_empty()
        {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    self.settings_category = self.settings_category.saturating_sub(1);
                    return Some(Input::Idle);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.settings_category =
                        (self.settings_category + 1).min(LAYOUT_CATEGORY_INDEX);
                    return Some(Input::Idle);
                }
                KeyCode::Enter => {
                    self.client.pane_focus = crate::client::navigation::PaneFocus::Right;
                    return Some(Input::Idle);
                }
                _ => {}
            }
        }
        if self.is_layout_category()
            && self.client.pane_focus == crate::client::navigation::PaneFocus::Right
        {
            return self.layout_editor_key(key);
        }
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        if !(ctrl && matches!(key.code, KeyCode::Char('d' | 'u')))
            && key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        // The information header can fill a short viewport. A change key first
        // reveals the selected preference instead of changing a hidden value.
        if self.settings_view.total.get() > 0
            && !self.settings_view.selected_visible.get()
            && matches!(
                key.code,
                KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Char('h' | 'l' | ' ')
                    | KeyCode::Enter
                    | KeyCode::Delete
                    | KeyCode::Backspace
            )
        {
            self.settings_view.follow_selection.set(true);
            return Some(Input::Idle);
        }
        let field = self.settings_field();
        let current = self.setting_index(field);
        let code = key.code;
        if let Some(range) = field.range() {
            let big = key.modifiers.contains(KeyModifiers::SHIFT);
            let up = match code {
                KeyCode::Left => Some(false),
                KeyCode::Right => Some(true),
                _ => None,
            };
            if let Some(up) = up {
                let value = range.nudge(current as u16, up, big);
                if usize::from(value) != current {
                    self.choose_setting(field, usize::from(value));
                }
                self.settings_view.follow_selection.set(true);
                return Some(Input::Idle);
            }
            if matches!(code, KeyCode::Enter | KeyCode::Char(' ')) {
                self.settings_view.follow_selection.set(true);
                return Some(Input::Idle);
            }
        }
        let count = self.setting_choice_count(field);
        match code {
            KeyCode::Char('r') => {
                self.refresh_program_info();
                self.request_terminal_scan();
                return Some(Input::Idle);
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                let step = self.settings_view.height.get().saturating_sub(1).max(1);
                self.move_settings_view(code == KeyCode::PageDown, step);
                return Some(Input::Idle);
            }
            KeyCode::Char('u' | 'd') if ctrl => {
                let step = self.settings_view.height.get().saturating_sub(1).max(1);
                self.move_settings_view(code == KeyCode::Char('d'), step);
                return Some(Input::Idle);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.settings_cursor = self.settings_cursor.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.settings_cursor = (self.settings_cursor + 1).min(ALL_FIELDS.len() - 1)
            }
            KeyCode::Home => {
                self.settings_cursor = 0;
                self.settings_view.offset.set(0);
                self.settings_view.follow_selection.set(false);
                return Some(Input::Idle);
            }
            KeyCode::End | KeyCode::Char('G') => self.settings_cursor = ALL_FIELDS.len() - 1,
            KeyCode::Left if current > 0 => self.choose_setting(field, current - 1),
            KeyCode::Right if current + 1 < count => self.choose_setting(field, current + 1),
            KeyCode::Left | KeyCode::Right => {}
            KeyCode::Enter | KeyCode::Char(' ') => {
                if field == Field::Terminal {
                    self.open_terminal_picker();
                } else {
                    self.choose_setting(field, (current + 1) % count)
                }
            }
            KeyCode::Delete | KeyCode::Backspace => {
                let default = field.get(&Preferences::default());
                self.choose_setting(field, default);
            }
            _ => return None,
        }
        self.settings_view.follow_selection.set(true);
        Some(Input::Idle)
    }

    pub(super) fn scroll_settings(&mut self, down: bool) {
        if self.terminals.picker.is_some() {
            self.terminal_picker_key(event::KeyEvent::new(
                if down { KeyCode::Down } else { KeyCode::Up },
                KeyModifiers::NONE,
            ));
            return;
        }
        self.move_settings_view(down, 3);
    }

    fn move_settings_view(&mut self, down: bool, step: usize) {
        let view = &self.settings_view;
        let offset = if down {
            view.offset.get().saturating_add(step)
        } else {
            view.offset.get().saturating_sub(step)
        };
        view.offset
            .set(offset.min(view.total.get().saturating_sub(view.height.get())));
        view.follow_selection.set(false);
    }

    pub(super) fn render_settings(&self, f: &mut Frame<'_>, area: Rect) {
        let (left_area, right_area, _) = crate::kit::layout::split_dual_pane(
            area,
            self.client.pane_focus == crate::client::navigation::PaneFocus::Left,
        );
        if let Some(left) = left_area {
            self.render_settings_left(f, left);
        }
        if let Some(right) = right_area {
            if self.is_layout_category() {
                self.render_settings_layout_right(f, right);
            } else {
                self.render_settings_right(f, right, area);
            }
        }
    }

    fn render_settings_left(&self, f: &mut Frame<'_>, area: Rect) {
        let block = self.pane_card("客户端全局设置", true);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width < 4 || inner.height == 0 {
            return;
        }
        let mut lines: Vec<Line<'static>> = Vec::new();
        for (idx, cat) in SETTINGS_CATEGORIES.iter().enumerate() {
            let selected = idx == self.settings_category;
            let text = format!(" {} {}", if selected { "▸" } else { " " }, cat.label());
            lines.push(Line::styled(
                text,
                if selected {
                    crate::theme::selected()
                } else {
                    Style::default()
                },
            ));
        }
        let layout_selected = self.is_layout_category();
        lines.push(Line::styled(
            format!(
                " {} 6. 界面布局 (Layout)",
                if layout_selected { "▸" } else { " " }
            ),
            if layout_selected {
                crate::theme::selected()
            } else {
                Style::default()
            },
        ));
        lines.push(Line::styled(
            format!(" {}", "─".repeat(inner.width.saturating_sub(2) as usize)),
            crate::kit::theme::separator(),
        ));
        lines.push(Line::styled(" 状态恢复与退出控制", crate::kit::theme::label()));
        lines.push(Line::from(crate::theme::key_hints("   K 清理残留诊断锁")));
        lines.push(Line::from(crate::theme::key_hints("   q 仅关闭界面 (保持运行)")));
        lines.push(Line::from(crate::theme::key_hints("   Q 停止所有代理并彻底退出")));
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    }

    fn render_settings_right(&self, f: &mut Frame<'_>, area: Rect, full_area: Rect) {
        let block = self.pane_card("系统权限、运行路径与操作审计", false);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width < 4 || inner.height == 0 {
            self.settings_view.selected_visible.set(false);
            return;
        }
        let selected = self.settings_cursor.min(ALL_FIELDS.len() - 1);
        let label_width = ALL_FIELDS
            .iter()
            .map(|field| Line::from(t(field.label())).width())
            .max()
            .unwrap_or(0)
            + 2;
        let mut lines: Vec<(Line<'static>, Option<usize>)> = Vec::new();

        let row_width = inner.width.saturating_sub(1) as usize;
        for (index, (title, range)) in SECTIONS.iter().enumerate() {
            if range.start >= ALL_FIELDS.len() {
                break;
            }
            if index > 0 {
                lines.push((Line::raw(""), None));
            }
            let heading = format!(" {} ", t(title));
            let rule_len = row_width.saturating_sub(crate::kit::text::width(&heading));
            lines.push((
                Line::from(vec![
                    Span::styled(
                        heading,
                        Style::default().fg(MUTED).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "─".repeat(rule_len),
                        Style::default().fg(crate::kit::theme::FAINT),
                    ),
                ]),
                None,
            ));
            for row in range.clone() {
                lines.push((Line::raw(""), Some(row)));
                if row == selected {
                    let details = self
                        .client
                        .setting_details(ALL_FIELDS[row])
                        .into_iter()
                        .map(Line::raw)
                        .collect();
                    lines.extend(
                        program_info::wrap(details, inner.width.saturating_sub(1))
                            .into_iter()
                            .map(|line| (line, None)),
                    );
                }
            }
        }
        lines.push((Line::raw(""), None));
        // Runtime privilege, directory & socket byte check + audit trail section
        let tun_active = self.live().is_some_and(|s| s.tun);
        let tun_auth = if tun_active {
            "● 已授权运行 (TUN active)"
        } else if self
            .active_core()
            .and_then(|r| self.details.get(&r.instance.name))
            .is_some_and(|d| d.elevation_supported)
        {
            "○ 待授权 (支持管理员提权)"
        } else {
            "○ 未启用 TUN"
        };
        let state_dir = if self.state_dir.as_os_str().is_empty() {
            std::path::PathBuf::from("~/.astra/tui")
        } else {
            self.state_dir.clone()
        };
        let sock_path = state_dir.join("management.sock");
        let (sock_bytes, sock_max, sock_ok) = socket_path_byte_check(&sock_path);
        lines.push((
            Line::from(vec![
                Span::styled(" TUN 授权状态 : ", crate::kit::theme::label()),
                Span::styled(
                    tun_auth,
                    Style::default().fg(if tun_active { Color::Green } else { MUTED }),
                ),
            ]),
            None,
        ));
        lines.push((
            Line::styled(
                format!(" {}", "─".repeat(inner.width.saturating_sub(2) as usize)),
                crate::kit::theme::separator(),
            ),
            None,
        ));
        lines.push((
            Line::styled(" 运行目录与 Unix Socket 路径检查", crate::kit::theme::label()),
            None,
        ));
        lines.push((
            Line::raw(format!("  状态目录 : {} (权限 0o700)", state_dir.display())),
            None,
        ));
        lines.push((
            Line::from(vec![
                Span::raw(format!("  Socket路径: {sock_bytes} / {sock_max} 字节")),
                Span::styled(
                    if sock_ok { " ✓" } else { " ⚠ 超出 104 字节上限" },
                    Style::default().fg(if sock_ok { Color::Green } else { Color::Red }),
                ),
            ]),
            None,
        ));
        lines.push((
            Line::styled(
                format!(" {}", "─".repeat(inner.width.saturating_sub(2) as usize)),
                crate::kit::theme::separator(),
            ),
            None,
        ));
        lines.push((
            Line::styled(" 近期幂等操作记录 (operation_id)", crate::kit::theme::label()),
            None,
        ));
        if self.audit_trail.is_empty() {
            lines.push((
                Line::styled("  暂无近期变更操作记录", Style::default().fg(MUTED)),
                None,
            ));
        } else {
            for entry in self.audit_trail.iter().take(4) {
                let icon = if entry.ok { "✓" } else { "✕" };
                let color = if entry.ok { Color::Green } else { Color::Red };
                lines.push((
                    Line::from(vec![
                        Span::styled(format!("  {icon} "), Style::default().fg(color)),
                        Span::styled(format!("{} ", entry.operation_id), Style::default().fg(MUTED)),
                        Span::raw(format!("{} · {}", entry.action, entry.status)),
                    ]),
                    None,
                ));
            }
        }
        lines.push((Line::raw(""), None));
        lines.extend(
            self.settings_program_info(inner.width.saturating_sub(1))
                .into_iter()
                .map(|line| (line, None)),
        );
        let mut description_lines = vec![Line::styled(
            t(ALL_FIELDS[selected].description()).to_owned(),
            Style::default().fg(MUTED),
        )];
        if let Some(location) = self.client.setting_save_location(ALL_FIELDS[selected]) {
            description_lines.push(Line::styled(location, Style::default().fg(Color::DarkGray)));
        }
        let description = Paragraph::new(description_lines).wrap(Wrap { trim: true });
        let description_height = (description.line_count(inner.width.saturating_sub(2).max(1))
            as u16)
            .min(inner.height / 3);
        let list_height = inner.height.saturating_sub(description_height + 1).max(1) as usize;
        let selected_line = lines
            .iter()
            .position(|(_, row)| *row == Some(selected))
            .unwrap_or(0);
        let view = &self.settings_view;
        view.height.set(list_height);
        view.total.set(lines.len());
        let mut offset = view.offset.get();
        if view.follow_selection.get() {
            if selected_line < offset {
                offset = selected_line;
            } else if selected_line >= offset.saturating_add(list_height) {
                offset = selected_line.saturating_sub(list_height.saturating_sub(1));
            }
        }
        offset = offset.min(lines.len().saturating_sub(list_height));
        view.offset.set(offset);
        view.selected_visible
            .set(selected_line >= offset && selected_line < offset + list_height);
        let focused = self.is_pane_focused(false);
        for (line_index, (line, row)) in lines.iter().enumerate().skip(offset).take(list_height) {
            let y = inner.y + (line_index - offset) as u16;
            let rect = Rect::new(inner.x, y, inner.width.saturating_sub(1), 1);
            let Some(row) = *row else {
                f.render_widget(Paragraph::new(line.clone()), rect);
                continue;
            };
            self.render_setting_row(f, rect, row, row == selected && focused, label_width);
        }
        if lines.len() > list_height {
            use ratatui::widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState};
            let mut state =
                ScrollbarState::new(lines.len().saturating_sub(list_height) + 1).position(offset);
            f.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .begin_symbol(None)
                    .end_symbol(None),
                Rect::new(inner.x, inner.y, inner.width, list_height as u16),
                &mut state,
            );
        }
        if description_height > 0 {
            let rule_y = inner.bottom().saturating_sub(description_height + 1);
            if rule_y >= inner.y + list_height as u16
                && rule_y < inner.bottom() - description_height
            {
                f.render_widget(
                    Paragraph::new("─".repeat(inner.width.saturating_sub(2) as usize))
                        .style(Style::default().fg(crate::kit::theme::FAINT)),
                    Rect::new(inner.x + 1, rule_y, inner.width.saturating_sub(2), 1),
                );
            }
            f.render_widget(
                description,
                Rect::new(
                    inner.x + 1,
                    inner.bottom() - description_height,
                    inner.width.saturating_sub(2),
                    description_height,
                ),
            );
        }
        self.render_terminal_picker(f, full_area);
    }

    fn render_settings_layout_right(&self, f: &mut Frame<'_>, area: Rect) {
        let block = self.pane_card("界面布局 (Layout)", false);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width < 4 || inner.height == 0 {
            self.settings_view.selected_visible.set(false);
            return;
        }
        let sections = build_layout_sections(&self.client.preferences.layout);
        let mut flat: Vec<LayoutEntry> = Vec::new();
        let mut lines: Vec<(Line<'static>, Option<usize>)> = Vec::new();
        let row_width = inner.width.saturating_sub(1) as usize;
        for (sec_idx, (title, entries)) in sections.into_iter().enumerate() {
            if sec_idx > 0 {
                lines.push((Line::raw(""), None));
            }
            let heading = format!(" {title} ");
            let rule_len = row_width.saturating_sub(crate::kit::text::width(&heading));
            lines.push((
                Line::from(vec![
                    Span::styled(
                        heading,
                        Style::default().fg(MUTED).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "─".repeat(rule_len),
                        Style::default().fg(crate::kit::theme::FAINT),
                    ),
                ]),
                None,
            ));
            for entry in entries {
                let row_idx = flat.len();
                flat.push(entry);
                lines.push((Line::raw(""), Some(row_idx)));
            }
        }
        let selected = self
            .settings_view
            .layout_cursor
            .min(flat.len().saturating_sub(1));
        let description = Paragraph::new(Line::styled(
            "Space / Enter 切换显隐 · Alt+↑↓ 或 [ / ] 调整顺序 · R / Backspace 重置默认布局",
            Style::default().fg(MUTED),
        ))
        .wrap(Wrap { trim: true });
        let description_height = (description.line_count(inner.width.saturating_sub(2).max(1))
            as u16)
            .min(inner.height / 3);
        let list_height = inner.height.saturating_sub(description_height + 1).max(1) as usize;
        let selected_line = lines
            .iter()
            .position(|(_, row)| *row == Some(selected))
            .unwrap_or(0);
        let view = &self.settings_view;
        view.height.set(list_height);
        view.total.set(lines.len());
        let mut offset = view.offset.get();
        if view.follow_selection.get() {
            if selected_line < offset {
                offset = selected_line;
            } else if selected_line >= offset.saturating_add(list_height) {
                offset = selected_line.saturating_sub(list_height.saturating_sub(1));
            }
        }
        offset = offset.min(lines.len().saturating_sub(list_height));
        view.offset.set(offset);
        view.selected_visible
            .set(selected_line >= offset && selected_line < offset + list_height);
        let focused = self.is_pane_focused(false);
        let label_width = 24usize;
        for (line_index, (line, row)) in lines.iter().enumerate().skip(offset).take(list_height) {
            let y = inner.y + (line_index - offset) as u16;
            let rect = Rect::new(inner.x, y, inner.width.saturating_sub(1), 1);
            let Some(row) = *row else {
                f.render_widget(Paragraph::new(line.clone()), rect);
                continue;
            };
            if let Some(&entry) = flat.get(row) {
                self.render_layout_row(f, rect, row, entry, row == selected && focused, label_width);
            }
        }
        if lines.len() > list_height {
            use ratatui::widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState};
            let mut state =
                ScrollbarState::new(lines.len().saturating_sub(list_height) + 1).position(offset);
            f.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .begin_symbol(None)
                    .end_symbol(None),
                Rect::new(inner.x, inner.y, inner.width, list_height as u16),
                &mut state,
            );
        }
        if description_height > 0 {
            let rule_y = inner.bottom().saturating_sub(description_height + 1);
            if rule_y >= inner.y + list_height as u16
                && rule_y < inner.bottom() - description_height
            {
                f.render_widget(
                    Paragraph::new("─".repeat(inner.width.saturating_sub(2) as usize))
                        .style(Style::default().fg(crate::kit::theme::FAINT)),
                    Rect::new(inner.x + 1, rule_y, inner.width.saturating_sub(2), 1),
                );
            }
            f.render_widget(
                description,
                Rect::new(
                    inner.x + 1,
                    inner.bottom() - description_height,
                    inner.width.saturating_sub(2),
                    description_height,
                ),
            );
        }
    }

    fn render_layout_row(
        &self,
        f: &mut Frame<'_>,
        rect: Rect,
        row: usize,
        entry: LayoutEntry,
        selected: bool,
        label_width: usize,
    ) {
        let marker = if selected { " › " } else { "   " };
        let layout = &self.client.preferences.layout;
        let (title, visible_opt, locked) = match entry {
            LayoutEntry::Page(pid) => {
                let vis = layout.page(pid).is_some_and(|p| p.visible);
                let label = format!("{} ({})", shell::page_tab_name(pid), t(pid.title_key()));
                (label, Some(vis), !pid.can_hide())
            }
            LayoutEntry::Module(pid, mid) => {
                let vis = layout.is_module_visible(pid, mid);
                (t(mid.title_key()).to_owned(), Some(vis), !mid.can_hide_on_page(pid))
            }
            LayoutEntry::Reset => ("重置默认布局".to_owned(), None, false),
        };
        let label = crate::kit::text::pad_cells(&title, label_width);
        let mut spans = vec![
            Span::styled(marker, Style::default().fg(crate::kit::theme::FOCUS)),
            Span::styled(
                label,
                if selected {
                    Style::default().add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                },
            ),
        ];
        if let Some(visible) = visible_opt {
            let box_str = if visible { "[x] " } else { "[ ] " };
            spans.push(Span::styled(
                box_str,
                if visible {
                    Style::default().fg(Color::Green)
                } else {
                    Style::default().fg(MUTED)
                },
            ));
            spans.push(Span::styled(
                if visible { "显示" } else { "隐藏" },
                if visible {
                    Style::default().fg(Color::Green)
                } else {
                    Style::default().fg(MUTED)
                },
            ));
            if locked {
                spans.push(Span::styled(" (固定)", Style::default().fg(MUTED)));
            }
        } else {
            spans.push(Span::styled(
                "[R] 恢复默认页面与模块顺序",
                Style::default().fg(crate::kit::theme::FOCUS),
            ));
        }
        self.hit(rect, Target::Setting(row, None));
        f.render_widget(Paragraph::new(Line::from(spans)), rect);
    }

    fn render_setting_row(
        &self,
        f: &mut Frame<'_>,
        rect: Rect,
        row: usize,
        selected: bool,
        label_width: usize,
    ) {
        let field = ALL_FIELDS[row];
        let current = self.setting_index(field);
        let marker = if selected { " › " } else { "   " };
        let label = crate::kit::text::pad_cells(t(field.label()), label_width);
        let mut spans = vec![
            Span::styled(marker, Style::default().fg(crate::kit::theme::FOCUS)),
            Span::styled(
                label,
                if selected {
                    Style::default().add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                },
            ),
        ];
        let prefix: usize = spans.iter().map(Span::width).sum();
        if let Some(range) = field.range() {
            let arrow = |enabled: bool| {
                Style::default().fg(if enabled {
                    crate::kit::theme::FOCUS
                } else {
                    crate::kit::theme::FAINT
                })
            };
            let value = format!(" {} ", field.value_label(&self.client.preferences));
            let value_width = Line::from(value.as_str()).width() as u16;
            let x = rect.x + prefix as u16;
            self.hit(
                Rect::new(x, rect.y, 2, 1).intersection(rect),
                Target::Setting(row, Some(0)),
            );
            self.hit(
                Rect::new(x + 2 + value_width, rect.y, 2, 1).intersection(rect),
                Target::Setting(row, Some(1)),
            );
            spans.push(Span::styled("‹ ", arrow(current > usize::from(range.min))));
            spans.push(Span::styled(value, crate::kit::theme::chip(true, selected)));
            spans.push(Span::styled(" ›", arrow(current < usize::from(range.max))));
            // Where the value sits in its range.
            spans.push(Span::raw("  "));
            spans.push(crate::kit::widgets::meter(
                current,
                usize::from(range.min),
                usize::from(range.max),
                10,
            ));
            f.render_widget(Paragraph::new(Line::from(spans)), rect);
            return;
        }
        if field == Field::Terminal {
            self.render_terminal_choice(f, rect, row, spans);
            return;
        }
        let swatch = |index: usize| (field == Field::Accent).then(|| Accent::ALL[index].color());
        let chip = |index: usize| -> Vec<Span<'static>> {
            let mut name = field.choice_label(index).to_owned();
            if field == Field::Colors && index == 0 {
                // Say what Auto resolved to, so a wrong detection is visible.
                name.push_str(&match self.detected_colors {
                    None => format!(" · {}", t("none")),
                    Some(u16::MAX) => " · 24-bit".into(),
                    Some(count) => format!(" · {count}"),
                });
            }
            let text = format!(" {name} ");
            let style = crate::kit::theme::chip(index == current, selected);
            match swatch(index) {
                Some(color) => vec![
                    Span::styled("■", Style::default().fg(color)),
                    Span::styled(text, style),
                ],
                None => vec![Span::styled(text, style)],
            }
        };
        let chips: Vec<Vec<Span<'static>>> = (0..field.choices().len()).map(chip).collect();
        let full: usize = chips
            .iter()
            .map(|c| c.iter().map(Span::width).sum::<usize>() + 1)
            .sum();
        let mut x = rect.x + prefix as u16;
        if prefix + full <= rect.width as usize {
            for (index, chip) in chips.into_iter().enumerate() {
                let width = chip.iter().map(Span::width).sum::<usize>() as u16;
                self.hit(
                    Rect::new(x, rect.y, width, 1).intersection(rect),
                    Target::Setting(row, Some(index)),
                );
                x += width + 1;
                spans.extend(chip);
                spans.push(Span::raw(" "));
            }
        } else {
            // Too narrow for every choice: show the current one and its position.
            spans.push(Span::styled("‹", Style::default().fg(MUTED)));
            spans.extend(std::iter::once(current).flat_map(chip).collect::<Vec<_>>());
            spans.push(Span::styled("›", Style::default().fg(MUTED)));
            spans.push(Span::styled(
                format!(" {}/{}", current + 1, field.choices().len()),
                Style::default().fg(Color::DarkGray),
            ));
            self.hit(rect, Target::Setting(row, None));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), rect);
    }
}

#[cfg(test)]
#[path = "../test/ui_settings_test.rs"]
mod tests;
