//! Workspace 5: Logs & Telemetry (live log tailing, session switcher, level/keyword filter, TUI logs).
use crate::kit::TextInput;
use crate::v2::{
    action::{KeyOutcome, LogSessionEntry, UiCommand},
    i18n::tr,
    state::AppState,
    theme::{display_width, pad_display, truncate_display},
};
use astra_model::logging::LogLevel;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
    Frame,
};
use std::sync::atomic::{AtomicUsize, Ordering};

const CYCLE_LEVELS: [LogLevel; 5] = [
    LogLevel::Error,
    LogLevel::Warn,
    LogLevel::Info,
    LogLevel::Debug,
    LogLevel::Trace,
];

pub struct State {
    pub scroll: usize,
    pub follow: bool,
    pub search_focused: bool,
    pub paused: bool,
    pub filter: TextInput,
    pub selected_line: Option<usize>,
    pub cleared_after_seq: u64,
    pub selected_session: Option<String>,
    pub viewport_height: AtomicUsize,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("scroll", &self.scroll)
            .field("follow", &self.follow)
            .field("search_focused", &self.search_focused)
            .field("paused", &self.paused)
            .field("filter", &self.filter.text)
            .field("selected_line", &self.selected_line)
            .field("cleared_after_seq", &self.cleared_after_seq)
            .field("selected_session", &self.selected_session)
            .field("viewport_height", &self.viewport_height)
            .finish()
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            scroll: 0,
            follow: true,
            search_focused: false,
            paused: false,
            filter: TextInput::default(),
            selected_line: None,
            cleared_after_seq: 0,
            selected_session: None,
            viewport_height: AtomicUsize::new(20),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HitAction {
    ToggleSource,
    PrevSession,
    NextSession,
    CycleLevel,
    ToggleFollow,
    FocusFilter,
    CopyLine,
    ClearView,
    SelectLine(usize),
}

#[derive(Clone, Debug)]
struct Hitbox {
    rect: Rect,
    action: HitAction,
}

const SHORTCUTS_ZH: &[(&str, &str)] = &[
    ("/", "过滤"),
    ("Space", "跟随/暂停"),
    ("L", "日志级别"),
    ("[/]", "会话"),
    ("T", "TUI日志"),
    ("y", "复制行"),
    ("C", "清屏"),
];

const SHORTCUTS_EN: &[(&str, &str)] = &[
    ("/", "Filter"),
    ("Space", "Follow/Pause"),
    ("L", "Level"),
    ("[/]", "Session"),
    ("T", "TUI log"),
    ("y", "Copy"),
    ("C", "Clear"),
];

pub fn captures_text_input(app: &AppState) -> bool {
    app.logs.search_focused
}

pub fn paste_text(app: &mut AppState, text: &str) {
    if !app.logs.search_focused {
        return;
    }
    app.logs.filter.insert(text);
    app.logs.scroll = 0;
    app.logs.selected_line = None;
}

pub fn shortcuts(app: &AppState) -> &'static [(&'static str, &'static str)] {
    match app.lang {
        crate::v2::i18n::Lang::En => SHORTCUTS_EN,
        _ => SHORTCUTS_ZH,
    }
}

fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

pub fn is_following(app: &AppState) -> bool {
    app.logs.follow && !app.logs.paused
}

fn set_follow(app: &mut AppState, follow: bool) {
    app.logs.follow = follow;
    app.logs.paused = !follow;
}

fn raw_source_lines_with_seq(app: &AppState) -> (u64, Vec<&str>) {
    if app.tui_log_enabled {
        if app.log_source.as_deref() == Some("@tui") && !app.log_lines.is_empty() {
            let seq = app.log_total_seq.max(app.log_lines.len() as u64);
            return (seq, app.log_lines.iter().map(String::as_str).collect());
        }
        if !app.tui_log_lines.is_empty() {
            let seq = app.tui_log_total_seq.max(app.tui_log_lines.len() as u64);
            return (seq, app.tui_log_lines.iter().map(String::as_str).collect());
        }
    }
    let seq = app.log_total_seq.max(app.log_lines.len() as u64);
    (seq, app.log_lines.iter().map(String::as_str).collect())
}

fn effective_clear_offset(app: &AppState, total_seq: u64, raw_len: usize) -> usize {
    if app.logs.cleared_after_seq == 0 {
        return 0;
    }
    let first_seq = total_seq.saturating_sub(raw_len as u64);
    app.logs
        .cleared_after_seq
        .saturating_sub(first_seq)
        .min(raw_len as u64) as usize
}

fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.is_ascii() {
        let n_len = needle.len();
        return haystack.char_indices().any(|(idx, _)| {
            haystack
                .get(idx..idx.saturating_add(n_len))
                .is_some_and(|slice| slice.eq_ignore_ascii_case(needle))
        });
    }
    let needle_lower = needle.to_lowercase();
    haystack.to_lowercase().contains(&needle_lower)
}

fn visible_lines(app: &AppState) -> (usize, usize, Vec<&str>) {
    let (total_seq, raw) = raw_source_lines_with_seq(app);
    let raw_len = raw.len();
    let clear_off = effective_clear_offset(app, total_seq, raw_len);
    let query = app.logs.filter.text.trim();
    let filtered: Vec<&str> = raw
        .into_iter()
        .skip(clear_off)
        .filter(|line| contains_ignore_case(line, query))
        .collect();
    (raw_len, clear_off, filtered)
}

fn visible_count(app: &AppState) -> usize {
    let (_, _, lines) = visible_lines(app);
    lines.len()
}

pub fn detect_log_level(line: &str) -> Option<LogLevel> {
    let upper = line.to_ascii_uppercase();
    if upper.contains("[ERROR]")
        || upper.contains("[ERR]")
        || upper.contains(" ERROR ")
        || upper.contains(" ERROR:")
        || upper.contains("LEVEL=ERROR")
        || upper.contains("\"LEVEL\":\"ERROR\"")
    {
        return Some(LogLevel::Error);
    }
    if upper.contains("[WARN]")
        || upper.contains("[WARNING]")
        || upper.contains(" WARN ")
        || upper.contains(" WARN:")
        || upper.contains(" WARNING ")
        || upper.contains("LEVEL=WARN")
        || upper.contains("\"LEVEL\":\"WARN\"")
    {
        return Some(LogLevel::Warn);
    }
    if upper.contains("[ROUTE]") || upper.contains(" ROUTE ") || upper.contains("LEVEL=ROUTE") {
        return Some(LogLevel::Route);
    }
    if upper.contains("[INFO]")
        || upper.contains(" INFO ")
        || upper.contains(" INFO:")
        || upper.contains("LEVEL=INFO")
        || upper.contains("\"LEVEL\":\"INFO\"")
    {
        return Some(LogLevel::Info);
    }
    if upper.contains("[DEBUG]")
        || upper.contains(" DEBUG ")
        || upper.contains(" DEBUG:")
        || upper.contains("LEVEL=DEBUG")
        || upper.contains("\"LEVEL\":\"DEBUG\"")
    {
        return Some(LogLevel::Debug);
    }
    if upper.contains("[TRACE]")
        || upper.contains(" TRACE ")
        || upper.contains(" TRACE:")
        || upper.contains("LEVEL=TRACE")
        || upper.contains("\"LEVEL\":\"TRACE\"")
    {
        return Some(LogLevel::Trace);
    }
    None
}

fn level_style(app: &AppState, level: Option<LogLevel>) -> Style {
    let t = &app.theme;
    match level {
        Some(LogLevel::Error) => t.danger_style(),
        Some(LogLevel::Warn) => t.warning_style(),
        Some(LogLevel::Route) => t.accent_style(),
        Some(LogLevel::Info) => t.info_style(),
        Some(LogLevel::Debug | LogLevel::Trace) => t.muted_style(),
        None => t.text_style(),
    }
}

fn find_match_ranges(line: &str, query: &str) -> Vec<(usize, usize)> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    if q.is_ascii() {
        let q_len = q.len();
        let mut cursor = 0usize;
        while cursor < line.len() {
            if let Some(slice) = line.get(cursor..cursor.saturating_add(q_len)) {
                if slice.eq_ignore_ascii_case(q) {
                    ranges.push((cursor, cursor + q_len));
                    cursor += q_len;
                    continue;
                }
            }
            if let Some(ch) = line[cursor..].chars().next() {
                cursor += ch.len_utf8();
            } else {
                break;
            }
        }
        return ranges;
    }

    let q_chars: Vec<char> = q.to_lowercase().chars().collect();
    if q_chars.is_empty() {
        return ranges;
    }
    let char_pos: Vec<(usize, char)> = line.char_indices().collect();
    let mut i = 0usize;
    while i < char_pos.len() {
        let end_i = i + q_chars.len();
        if end_i <= char_pos.len() {
            let start_byte = char_pos[i].0;
            let end_byte = char_pos
                .get(end_i)
                .map_or(line.len(), |(b, _)| *b);
            if line[start_byte..end_byte].to_lowercase() == q.to_lowercase() {
                ranges.push((start_byte, end_byte));
                i = end_i;
                continue;
            }
        }
        i += 1;
    }
    ranges
}

fn styled_log_line(
    app: &AppState,
    text: &str,
    query: &str,
    selected: bool,
    width: usize,
) -> Line<'static> {
    let t = &app.theme;
    let clipped = truncate_display(text, width);
    let base_style = if selected {
        t.selection_style()
    } else {
        level_style(app, detect_log_level(&clipped))
    };

    let highlight_style = if t.is_mono() {
        Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
    } else {
        t.accent_style().add_modifier(Modifier::REVERSED)
    };

    let ranges = find_match_ranges(&clipped, query);
    if ranges.is_empty() {
        if selected {
            return Line::styled(pad_display(&clipped, width), base_style);
        }
        return Line::styled(clipped, base_style);
    }

    let mut spans = Vec::new();
    let mut pos = 0usize;
    for (start, end) in ranges {
        if start > pos {
            spans.push(Span::styled(clipped[pos..start].to_owned(), base_style));
        }
        spans.push(Span::styled(
            clipped[start..end].to_owned(),
            highlight_style,
        ));
        pos = end;
    }
    if pos < clipped.len() {
        spans.push(Span::styled(clipped[pos..].to_owned(), base_style));
    }
    if selected {
        let used = display_width(&clipped);
        if used < width {
            spans.push(Span::styled(" ".repeat(width - used), base_style));
        }
    }
    Line::from(spans)
}

fn current_session_index(app: &AppState) -> usize {
    if app.log_sessions.is_empty() {
        return 0;
    }
    if let Some(id) = &app.logs.selected_session {
        if let Some(pos) = app.log_sessions.iter().position(|s| &s.id == id) {
            return pos;
        }
    }
    app.log_sessions
        .iter()
        .position(|s| s.current)
        .unwrap_or(0)
}

fn format_session_pill(app: &AppState) -> String {
    let l = app.lang;
    if app.log_sessions.is_empty() {
        return format!(" {} ", tr(l, "会话: 实时", "Session: Live"));
    }
    let idx = current_session_index(app);
    let entry: &LogSessionEntry = &app.log_sessions[idx];
    let tag = if entry.current {
        tr(l, "当前", "Live").to_owned()
    } else {
        entry
            .started_ms
            .parse::<i64>()
            .ok()
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|dt| dt.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
            .unwrap_or_else(|| truncate_display(&entry.id, 10))
    };
    format!(" ◀ {}/{} {} ▶ ", idx + 1, app.log_sessions.len(), tag)
}

fn toggle_tui_source(app: &mut AppState) {
    let next = !app.tui_log_enabled;
    app.tui_log_enabled = next;
    app.logs.selected_session = None;
    app.logs.cleared_after_seq = 0;
    app.logs.scroll = 0;
    app.logs.selected_line = None;
    set_follow(app, true);
    app.log_sessions.clear();
    app.send(UiCommand::ToggleTuiLog(next));
    if next {
        app.log_source = Some("@tui".into());
        app.log_lines.clear();
        app.send(UiCommand::LoadLogSessions {
            source: "@tui".into(),
        });
    } else if let Some(inst) = app.active_instance_name().map(str::to_owned) {
        app.log_source = Some(inst.clone());
        app.log_lines.clear();
        app.send(UiCommand::LoadLogSessions {
            source: inst.clone(),
        });
        app.send(UiCommand::TailLogs {
            source: inst,
            session_id: None,
            reset: true,
        });
    } else {
        app.log_source = None;
        app.log_lines.clear();
    }
}

fn cycle_session(app: &mut AppState, delta: isize) {
    if app.log_sessions.is_empty() {
        if let Some(source) = active_source_name(app) {
            app.send(UiCommand::LoadLogSessions { source });
        }
        return;
    }
    let cur = current_session_index(app) as isize;
    let len = app.log_sessions.len() as isize;
    let next_idx = (cur + delta).clamp(0, len - 1) as usize;
    let entry = app.log_sessions[next_idx].clone();
    let session_id = (!entry.current).then(|| entry.id.clone());
    app.logs.selected_session = session_id.clone();
    app.logs.cleared_after_seq = 0;
    app.logs.scroll = 0;
    app.logs.selected_line = None;
    set_follow(app, entry.current);

    if let Some(source) = active_source_name(app) {
        app.send(UiCommand::TailLogs {
            source,
            session_id,
            reset: true,
        });
    }
}

fn active_source_name(app: &AppState) -> Option<String> {
    if app.tui_log_enabled {
        Some("@tui".to_owned())
    } else {
        app.log_source
            .clone()
            .or_else(|| app.active_instance_name().map(str::to_owned))
    }
}

fn cycle_log_level(app: &mut AppState) {
    if app.tui_log_enabled {
        app.set_toast(
            false,
            tr(
                app.lang,
                "TUI 内部日志不支持动态调整级别，请按 T 切回实例日志",
                "Press T to switch to an instance log to adjust log level",
            ),
        );
        return;
    }
    let instance = app
        .log_source
        .as_deref()
        .filter(|s| *s != "@tui")
        .map(str::to_owned)
        .or_else(|| app.active_instance_name().map(str::to_owned));
    let Some(instance) = instance else {
        app.set_toast(
            false,
            tr(app.lang, "当前无活动实例", "No active instance"),
        );
        return;
    };
    let next = match CYCLE_LEVELS.iter().position(|&lvl| lvl == app.log_level) {
        Some(idx) => CYCLE_LEVELS[(idx + 1) % CYCLE_LEVELS.len()],
        None => LogLevel::Info,
    };
    app.log_level = next;
    app.send(UiCommand::SetLogLevel {
        instance,
        level: next,
    });
}

fn toggle_follow(app: &mut AppState) {
    let view_h = app.logs.viewport_height.load(Ordering::Relaxed).max(1);
    let total = visible_count(app);
    let max_scroll = total.saturating_sub(view_h);
    if is_following(app) {
        app.logs.scroll = max_scroll;
        if total > 0 && app.logs.selected_line.is_none() {
            app.logs.selected_line = Some(total - 1);
        }
        set_follow(app, false);
    } else {
        app.logs.scroll = max_scroll;
        app.logs.selected_line = None;
        set_follow(app, true);
    }
}

fn scroll_step(app: &mut AppState, delta: isize) {
    let view_h = app.logs.viewport_height.load(Ordering::Relaxed).max(1);
    let total = visible_count(app);
    if total == 0 {
        return;
    }
    let last_idx = total - 1;
    let max_scroll = total.saturating_sub(view_h);

    if delta < 0 {
        let base_scroll = if is_following(app) {
            max_scroll
        } else {
            app.logs.scroll.min(max_scroll)
        };
        let base_sel = if is_following(app) {
            last_idx
        } else {
            app.logs
                .selected_line
                .unwrap_or_else(|| (base_scroll + view_h.saturating_sub(1)).min(last_idx))
                .min(last_idx)
        };
        set_follow(app, false);
        let step = delta.unsigned_abs();
        let next_sel = base_sel.saturating_sub(step);
        app.logs.selected_line = Some(next_sel);
        if next_sel < base_scroll {
            app.logs.scroll = next_sel;
        } else {
            app.logs.scroll = base_scroll;
        }
    } else if delta > 0 {
        if is_following(app) {
            return;
        }
        let step = delta as usize;
        let base_scroll = app.logs.scroll.min(max_scroll);
        let base_sel = app
            .logs
            .selected_line
            .unwrap_or(base_scroll)
            .min(last_idx);
        let next_sel = (base_sel + step).min(last_idx);
        app.logs.selected_line = Some(next_sel);
        let mut next_scroll = base_scroll;
        if next_sel >= next_scroll + view_h {
            next_scroll = (next_sel + 1 - view_h).min(max_scroll);
        }
        app.logs.scroll = next_scroll;
    }
}

fn scroll_page(app: &mut AppState, up: bool) {
    let view_h = app.logs.viewport_height.load(Ordering::Relaxed).max(1);
    let step = view_h.saturating_sub(2).max(1) as isize;
    scroll_step(app, if up { -step } else { step });
}

fn jump_top(app: &mut AppState) {
    set_follow(app, false);
    app.logs.scroll = 0;
    let total = visible_count(app);
    app.logs.selected_line = (total > 0).then_some(0);
}

fn jump_bottom(app: &mut AppState) {
    let view_h = app.logs.viewport_height.load(Ordering::Relaxed).max(1);
    let total = visible_count(app);
    let max_scroll = total.saturating_sub(view_h);
    app.logs.scroll = max_scroll;
    app.logs.selected_line = total.checked_sub(1);
    set_follow(app, true);
}

fn copy_selected_line(app: &mut AppState) {
    let text = {
        let (_, _, lines) = visible_lines(app);
        if lines.is_empty() {
            None
        } else {
            let idx = if is_following(app) {
                app.logs
                    .selected_line
                    .unwrap_or(lines.len() - 1)
                    .min(lines.len() - 1)
            } else {
                app.logs
                    .selected_line
                    .unwrap_or_else(|| app.logs.scroll.min(lines.len() - 1))
                    .min(lines.len() - 1)
            };
            Some(lines[idx].to_owned())
        }
    };
    let Some(text) = text else {
        app.set_toast(
            false,
            tr(app.lang, "当前没有可复制的日志行", "No log line to copy"),
        );
        return;
    };
    app.send(UiCommand::CopyToClipboard {
        label: tr(app.lang, "日志行", "log line").into(),
        text,
    });
}

fn clear_visible_logs(app: &mut AppState) {
    let (total_seq, _) = raw_source_lines_with_seq(app);
    app.logs.cleared_after_seq = total_seq;
    app.logs.scroll = 0;
    app.logs.selected_line = None;
    set_follow(app, true);
    app.set_toast(
        true,
        tr(app.lang, "已清空当前可见日志视图", "Cleared visible log view"),
    );
}

fn handle_filter_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    match key.code {
        KeyCode::Esc => {
            app.logs.filter = TextInput::default();
            app.logs.search_focused = false;
            app.logs.scroll = 0;
            app.logs.selected_line = None;
            KeyOutcome::Handled
        }
        KeyCode::Enter => {
            app.logs.search_focused = false;
            app.logs.scroll = 0;
            app.logs.selected_line = None;
            KeyOutcome::Handled
        }
        _ => {
            app.logs.filter.key(key);
            app.logs.scroll = 0;
            app.logs.selected_line = None;
            KeyOutcome::Handled
        }
    }
}

pub fn handle_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    if app.logs.search_focused {
        return handle_filter_key(app, key);
    }
    if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
        return KeyOutcome::Ignored;
    }

    match key.code {
        KeyCode::Char('T') => {
            toggle_tui_source(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('L') => {
            cycle_log_level(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('[') => {
            cycle_session(app, 1);
            KeyOutcome::Handled
        }
        KeyCode::Char(']') => {
            cycle_session(app, -1);
            KeyOutcome::Handled
        }
        KeyCode::Char(' ') => {
            toggle_follow(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('/') => {
            app.logs.search_focused = true;
            KeyOutcome::Handled
        }
        KeyCode::Up | KeyCode::Char('k') => {
            scroll_step(app, -1);
            KeyOutcome::Handled
        }
        KeyCode::Down | KeyCode::Char('j') => {
            scroll_step(app, 1);
            KeyOutcome::Handled
        }
        KeyCode::PageUp => {
            scroll_page(app, true);
            KeyOutcome::Handled
        }
        KeyCode::PageDown => {
            scroll_page(app, false);
            KeyOutcome::Handled
        }
        KeyCode::Char('g') | KeyCode::Home => {
            jump_top(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('G') | KeyCode::End => {
            jump_bottom(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('y') => {
            copy_selected_line(app);
            KeyOutcome::Handled
        }
        KeyCode::Char('C') => {
            clear_visible_logs(app);
            KeyOutcome::Handled
        }
        KeyCode::Esc if !app.logs.filter.text.is_empty() => {
            app.logs.filter = TextInput::default();
            app.logs.scroll = 0;
            app.logs.selected_line = None;
            KeyOutcome::Handled
        }
        _ => KeyOutcome::Ignored,
    }
}

struct LayoutPlan {
    toolbar_row2: Rect,
    body_rect: Rect,
    pills: Vec<(Rect, HitAction, String, Style)>,
    top_index: usize,
    total_visible: usize,
}

fn push_toolbar_pill(
    pills: &mut Vec<(Rect, HitAction, String, Style)>,
    hitboxes: &mut Vec<Hitbox>,
    x: &mut u16,
    max_x: u16,
    y: u16,
    label: String,
    style: Style,
    action: HitAction,
) {
    let avail = max_x.saturating_sub(*x) as usize;
    if avail < 2 {
        return;
    }
    let clipped = truncate_display(&label, avail);
    let w = display_width(&clipped) as u16;
    if w == 0 {
        return;
    }
    let rect = Rect::new(*x, y, w, 1);
    pills.push((rect, action.clone(), clipped, style));
    hitboxes.push(Hitbox { rect, action });
    *x = x.saturating_add(w + 1);
}

fn build_layout(app: &AppState, area: Rect) -> (LayoutPlan, Vec<Hitbox>) {
    let t = &app.theme;
    let l = app.lang;
    let mut hitboxes = Vec::new();
    let mut pills = Vec::new();

    let block = Block::default().borders(Borders::ALL);
    let inner = block.inner(area);

    let chunks = if inner.height >= 4 {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .split(inner)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(0),
                Constraint::Length(0),
                Constraint::Min(1),
            ])
            .split(inner)
    };
    let toolbar_row1 = chunks[0];
    let toolbar_row2 = chunks[1];
    let body_rect = chunks[2];

    if toolbar_row1.height == 1 && toolbar_row1.width > 4 {
        let mut x = toolbar_row1.x;
        let max_x = toolbar_row1.x.saturating_add(toolbar_row1.width);

        let source_label = if app.tui_log_enabled {
            format!(" {} ", tr(l, "TUI 内部日志", "TUI Logs"))
        } else {
            let src = active_source_name(app).unwrap_or_else(|| "-".into());
            format!(
                " {}: {} ",
                tr(l, "实例", "Source"),
                truncate_display(&src, 14)
            )
        };
        push_toolbar_pill(
            &mut pills,
            &mut hitboxes,
            &mut x,
            max_x,
            toolbar_row1.y,
            source_label,
            t.pill_style(true),
            HitAction::ToggleSource,
        );

        let session_text = format_session_pill(app);
        let session_w = display_width(&session_text) as u16;
        if x.saturating_add(session_w) <= max_x {
            let full_rect = Rect::new(x, toolbar_row1.y, session_w, 1);
            pills.push((
                full_rect,
                HitAction::NextSession,
                session_text,
                t.surface_alt_style(),
            ));
            let mid = session_w / 2;
            hitboxes.push(Hitbox {
                rect: Rect::new(x, toolbar_row1.y, mid.max(1), 1),
                action: HitAction::PrevSession,
            });
            hitboxes.push(Hitbox {
                rect: Rect::new(
                    x.saturating_add(mid),
                    toolbar_row1.y,
                    session_w.saturating_sub(mid).max(1),
                    1,
                ),
                action: HitAction::NextSession,
            });
            x = x.saturating_add(session_w + 1);
        }

        let lvl_label = format!(
            " {}: {} ",
            tr(l, "级别", "Level"),
            app.log_level.as_str().to_ascii_uppercase()
        );
        let lvl_style = level_style(app, Some(app.log_level));
        push_toolbar_pill(
            &mut pills,
            &mut hitboxes,
            &mut x,
            max_x,
            toolbar_row1.y,
            lvl_label,
            lvl_style,
            HitAction::CycleLevel,
        );

        let following = is_following(app);
        let follow_label = if following {
            format!(" ● {} ", tr(l, "实时跟随", "FOLLOW"))
        } else {
            format!(" ❚❚ {} ", tr(l, "已暂停", "PAUSED"))
        };
        let follow_style = if following {
            t.badge_running()
        } else {
            t.warning_style().add_modifier(Modifier::REVERSED)
        };
        push_toolbar_pill(
            &mut pills,
            &mut hitboxes,
            &mut x,
            max_x,
            toolbar_row1.y,
            follow_label,
            follow_style,
            HitAction::ToggleFollow,
        );

        push_toolbar_pill(
            &mut pills,
            &mut hitboxes,
            &mut x,
            max_x,
            toolbar_row1.y,
            format!(" {} ", tr(l, "y复制", "y Copy")),
            t.surface_alt_style(),
            HitAction::CopyLine,
        );
        push_toolbar_pill(
            &mut pills,
            &mut hitboxes,
            &mut x,
            max_x,
            toolbar_row1.y,
            format!(" {} ", tr(l, "C清空", "C Clear")),
            t.surface_alt_style(),
            HitAction::ClearView,
        );
    }

    if toolbar_row2.height == 1 && toolbar_row2.width > 4 {
        hitboxes.push(Hitbox {
            rect: toolbar_row2,
            action: HitAction::FocusFilter,
        });
    }

    let (_, _, lines) = visible_lines(app);
    let total_visible = lines.len();
    let view_h = (body_rect.height as usize).max(1);
    let max_scroll = total_visible.saturating_sub(view_h);
    let top_index = if is_following(app) {
        max_scroll
    } else {
        app.logs.scroll.min(max_scroll)
    };

    for row_off in 0..body_rect.height as usize {
        let abs_idx = top_index + row_off;
        if abs_idx < total_visible {
            hitboxes.push(Hitbox {
                rect: Rect::new(
                    body_rect.x,
                    body_rect.y.saturating_add(row_off as u16),
                    body_rect.width,
                    1,
                ),
                action: HitAction::SelectLine(abs_idx),
            });
        }
    }

    (
        LayoutPlan {
            toolbar_row2,
            body_rect,
            pills,
            top_index,
            total_visible,
        },
        hitboxes,
    )
}

pub fn render(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let l = app.lang;
    let title = format!(" {} ", tr(l, "5 · 日志流 (Logs)", "5 · Logs"));
    let block = t.panel_block(title, !app.logs.search_focused);
    frame.render_widget(block, area);

    if area.width < 12 || area.height < 4 {
        return;
    }

    let (plan, _) = build_layout(app, area);
    if plan.body_rect.height > 0 {
        app.logs
            .viewport_height
            .store(plan.body_rect.height as usize, Ordering::Relaxed);
    }

    // Toolbar row 1: clickable pills
    for (rect, _, label, style) in &plan.pills {
        frame.render_widget(
            Paragraph::new(Line::styled(label.as_str(), *style)),
            *rect,
        );
    }

    // Toolbar row 2: inline filter + counter
    if plan.toolbar_row2.height == 1 && plan.toolbar_row2.width > 4 {
        let (raw_len, clear_off, visible) = visible_lines(app);
        let right_stats = if clear_off > 0 {
            format!(
                " {}/{} ({}: {}) ",
                visible.len(),
                raw_len.saturating_sub(clear_off),
                tr(l, "已隐藏", "hidden"),
                clear_off
            )
        } else {
            format!(" {}/{} ", visible.len(), raw_len)
        };
        let stats_w = display_width(&right_stats);
        let row2_w = plan.toolbar_row2.width as usize;
        let left_budget = row2_w.saturating_sub(stats_w);

        let mut left_spans = Vec::new();
        if app.logs.search_focused {
            left_spans.push(Span::styled(" / ", t.accent_style()));
            let avail = left_budget.saturating_sub(5);
            left_spans.push(Span::styled(
                truncate_display(&app.logs.filter.text, avail),
                t.text_style(),
            ));
            left_spans.push(Span::styled("█", t.accent_style()));
        } else if !app.logs.filter.text.is_empty() {
            left_spans.push(Span::styled(" / ", t.accent_style()));
            let avail = left_budget.saturating_sub(14);
            left_spans.push(Span::styled(
                truncate_display(&app.logs.filter.text, avail),
                t.text_style(),
            ));
            left_spans.push(Span::styled(
                tr(l, " (Esc 清空)", " (Esc clear)"),
                t.muted_style(),
            ));
        } else {
            left_spans.push(Span::styled(
                truncate_display(
                    tr(
                        l,
                        " / 输入关键字过滤 · ↑/↓/滚轮 翻阅 · Space 跟随",
                        " / Filter logs · ↑/↓/Wheel scroll · Space follow",
                    ),
                    left_budget,
                ),
                t.muted_style(),
            ));
        }
        let left_used: usize = left_spans
            .iter()
            .map(|s| display_width(s.content.as_ref()))
            .sum();
        let pad = row2_w.saturating_sub(left_used + stats_w);
        if pad > 0 {
            left_spans.push(Span::raw(" ".repeat(pad)));
        }
        left_spans.push(Span::styled(right_stats, t.muted_style()));
        let bg = if app.logs.search_focused {
            t.surface_alt_style()
        } else {
            t.surface_style()
        };
        frame.render_widget(
            Paragraph::new(Line::from(left_spans)).style(bg),
            plan.toolbar_row2,
        );
    }

    // Body: log stream
    if plan.body_rect.height == 0 || plan.body_rect.width == 0 {
        return;
    }

    let (_, clear_off, lines) = visible_lines(app);
    if lines.is_empty() {
        let empty_msg = if !app.logs.filter.text.trim().is_empty() {
            tr(
                l,
                "没有匹配当前过滤条件的日志行（按 Esc 清空过滤）。",
                "No log lines match the current filter (press Esc to clear).",
            )
        } else if clear_off > 0 {
            tr(
                l,
                "已清空本地日志视图，等待新日志写入（按 T 或 [/] 切换源重置）。",
                "Local view cleared; waiting for new log lines (press T or [/] to reset).",
            )
        } else {
            tr(
                l,
                "等待日志输出… 启动实例或按 T 切换到 TUI 内部日志。",
                "Waiting for log output... start an instance or press T for TUI logs.",
            )
        };
        frame.render_widget(
            Paragraph::new(Line::styled(
                truncate_display(empty_msg, plan.body_rect.width as usize),
                t.muted_style(),
            )),
            plan.body_rect,
        );
        return;
    }

    let view_h = plan.body_rect.height as usize;
    let body_w = plan.body_rect.width as usize;
    let following = is_following(app);
    let sel_idx = if following {
        None
    } else {
        app.logs
            .selected_line
            .map(|i| i.min(plan.total_visible.saturating_sub(1)))
    };
    let query = app.logs.filter.text.trim();

    let mut rendered = Vec::with_capacity(view_h);
    for (rel, line) in lines
        .iter()
        .skip(plan.top_index)
        .take(view_h)
        .enumerate()
    {
        let abs_idx = plan.top_index + rel;
        let is_selected = sel_idx == Some(abs_idx);
        rendered.push(styled_log_line(app, line, query, is_selected, body_w));
    }
    frame.render_widget(Paragraph::new(rendered), plan.body_rect);
}

pub fn handle_mouse(app: &mut AppState, mouse: MouseEvent, area: Rect) -> bool {
    if area.width < 12 || area.height < 4 {
        return false;
    }
    let (plan, hitboxes) = build_layout(app, area);
    if plan.body_rect.height > 0 {
        app.logs
            .viewport_height
            .store(plan.body_rect.height as usize, Ordering::Relaxed);
    }

    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            for hb in hitboxes.iter().rev() {
                if rect_contains(hb.rect, mouse.column, mouse.row) {
                    match &hb.action {
                        HitAction::ToggleSource => {
                            app.logs.search_focused = false;
                            toggle_tui_source(app);
                        }
                        HitAction::PrevSession => {
                            app.logs.search_focused = false;
                            cycle_session(app, 1);
                        }
                        HitAction::NextSession => {
                            app.logs.search_focused = false;
                            cycle_session(app, -1);
                        }
                        HitAction::CycleLevel => {
                            app.logs.search_focused = false;
                            cycle_log_level(app);
                        }
                        HitAction::ToggleFollow => {
                            app.logs.search_focused = false;
                            toggle_follow(app);
                        }
                        HitAction::FocusFilter => {
                            app.logs.search_focused = true;
                        }
                        HitAction::CopyLine => {
                            app.logs.search_focused = false;
                            copy_selected_line(app);
                        }
                        HitAction::ClearView => {
                            app.logs.search_focused = false;
                            clear_visible_logs(app);
                        }
                        HitAction::SelectLine(idx) => {
                            app.logs.search_focused = false;
                            set_follow(app, false);
                            app.logs.selected_line = Some(*idx);
                            app.logs.scroll = plan.top_index;
                        }
                    }
                    return true;
                }
            }
            false
        }
        MouseEventKind::ScrollUp if rect_contains(plan.body_rect, mouse.column, mouse.row) => {
            scroll_step(app, -3);
            true
        }
        MouseEventKind::ScrollDown if rect_contains(plan.body_rect, mouse.column, mouse.row) => {
            let view_h = (plan.body_rect.height as usize).max(1);
            let max_scroll = plan.total_visible.saturating_sub(view_h);
            if !is_following(app) {
                let next_scroll = (app.logs.scroll + 3).min(max_scroll);
                app.logs.scroll = next_scroll;
                app.logs.selected_line = app
                    .logs
                    .selected_line
                    .map(|s| (s + 3).min(plan.total_visible.saturating_sub(1)));
                if next_scroll >= max_scroll {
                    set_follow(app, true);
                    app.logs.selected_line = None;
                }
            }
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v2::{
        action::{BackendEvent, WorkspaceTab},
        shell,
    };
    use ratatui::{backend::TestBackend, Terminal};
    use std::path::PathBuf;
    use tokio::sync::mpsc;

    fn make_app() -> (AppState, mpsc::Receiver<UiCommand>) {
        let (tx, rx) = mpsc::channel(256);
        let context = crate::windows::Context {
            executable: PathBuf::from("astra-tui"),
            home: PathBuf::from("state"),
            config: PathBuf::from("config"),
            bin: PathBuf::from("bin"),
            language: crate::i18n::Language::English,
        };
        let mut app = AppState::new(
            PathBuf::from("management.sock"),
            context,
            crate::windows::Launch::default(),
            tx,
        );
        app.active_instance = Some("core-hk".into());
        app.log_source = Some("core-hk".into());
        app.tab = WorkspaceTab::Logs;
        (app, rx)
    }

    fn seed_logs(app: &mut AppState, count: usize) {
        let mut lines = Vec::with_capacity(count);
        for i in 0..count {
            let line = match i % 5 {
                0 => format!("2026-12-05T11:00:{i:02}Z [ERROR] upstream timeout on node hk-{i}"),
                1 => format!("2026-12-05T11:00:{i:02}Z [WARN] dns fallback triggered for host-{i}"),
                2 => format!("2026-12-05T11:00:{i:02}Z [INFO] proxy connected via hk-{i}"),
                3 => format!("2026-12-05T11:00:{i:02}Z [DEBUG] handshake finished #{i}"),
                _ => format!("2026-12-05T11:00:{i:02}Z [TRACE] packet frame #{i}"),
            };
            lines.push(line);
        }
        app.apply_backend_event(BackendEvent::LogsAppended {
            source: "core-hk".into(),
            lines,
            reset: true,
        });
    }

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_logs_and_applies_level_and_keyword_styles() {
        let (mut app, _rx) = make_app();
        seed_logs(&mut app, 6);

        // Verify level detection and semantic styles
        assert_eq!(detect_log_level("[ERROR] failed"), Some(LogLevel::Error));
        assert_eq!(detect_log_level("[WARN] slow"), Some(LogLevel::Warn));
        assert_eq!(detect_log_level("[INFO] ready"), Some(LogLevel::Info));
        assert_eq!(detect_log_level("[DEBUG] detail"), Some(LogLevel::Debug));
        assert_eq!(detect_log_level("[TRACE] pkt"), Some(LogLevel::Trace));
        assert_eq!(
            level_style(&app, Some(LogLevel::Error)),
            app.theme.danger_style()
        );
        assert_eq!(
            level_style(&app, Some(LogLevel::Warn)),
            app.theme.warning_style()
        );
        assert_eq!(
            level_style(&app, Some(LogLevel::Info)),
            app.theme.info_style()
        );
        assert_eq!(
            level_style(&app, Some(LogLevel::Debug)),
            app.theme.muted_style()
        );

        let line = styled_log_line(
            &app,
            "2026-12-05 [ERROR] upstream timeout",
            "UPSTREAM",
            false,
            60,
        );
        assert!(line.spans.iter().any(|s| {
            s.content.as_ref() == "upstream"
                && s.style.add_modifier.contains(Modifier::REVERSED)
        }));

        let backend = TestBackend::new(90, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| shell::render(&app, f)).unwrap();
        let txt = buffer_text(&terminal);
        assert!(txt.contains("FOLLOW"));
        assert!(txt.contains("core-hk"));
        assert!(txt.contains("INFO"));
    }

    #[test]
    fn filter_captures_text_input_and_filters_visible_lines() {
        let (mut app, _rx) = make_app();
        seed_logs(&mut app, 10);

        // Press '/' to focus filter
        assert_eq!(
            shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)),
            KeyOutcome::Handled
        );
        assert!(captures_text_input(&app));

        // Typing 'timeout' (which includes 't', a reserved global key!) must go to filter, not toggle TUN!
        for ch in "timeout".chars() {
            shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.logs.filter.text, "timeout");
        assert_eq!(app.tab, WorkspaceTab::Logs);

        // Enter commits filter and releases text input capture
        shell::handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!captures_text_input(&app));

        let (_, _, vis) = visible_lines(&app);
        assert_eq!(vis.len(), 2);
        assert!(vis.iter().all(|l| l.contains("timeout")));

        // Esc while browsing clears filter
        handle_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        let (_, _, vis_all) = visible_lines(&app);
        assert_eq!(vis_all.len(), 10);
    }

    #[test]
    fn follow_pause_scrolling_and_mouse_wheel_work() {
        let (mut app, _rx) = make_app();
        seed_logs(&mut app, 40);
        assert!(is_following(&app));

        let area = Rect::new(0, 0, 80, 14);
        let backend = TestBackend::new(80, 14);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(&app, f, area)).unwrap();

        // Scroll up pauses follow automatically
        handle_key(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert!(!is_following(&app));
        assert!(app.logs.paused);
        assert_eq!(app.logs.selected_line, Some(38));

        // 'g' jumps to top
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
        assert!(!is_following(&app));
        assert_eq!(app.logs.scroll, 0);
        assert_eq!(app.logs.selected_line, Some(0));

        // 'G' jumps to bottom and resumes follow
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
        assert!(is_following(&app));
        assert!(!app.logs.paused);

        // Space toggles pause and resume
        handle_key(&mut app, KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert!(!is_following(&app));
        handle_key(&mut app, KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert!(is_following(&app));

        // Mouse wheel up inside body pauses follow
        assert!(handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: 10,
                row: 5,
                modifiers: KeyModifiers::NONE,
            },
            area,
        ));
        assert!(!is_following(&app));
    }

    #[test]
    fn log_level_session_switch_tui_toggle_copy_and_clear_work() {
        let (mut app, mut rx) = make_app();
        seed_logs(&mut app, 5);
        app.log_sessions = vec![
            LogSessionEntry {
                id: "s-live".into(),
                started_ms: "1733396400000".into(),
                size: "1024".into(),
                current: true,
            },
            LogSessionEntry {
                id: "s-prev".into(),
                started_ms: "1733392800000".into(),
                size: "512".into(),
                current: false,
            },
        ];

        // 'L' cycles log level via SetLogLevel (Info -> Debug)
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('L'), KeyModifiers::SHIFT));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::SetLogLevel {
                ref instance,
                level: LogLevel::Debug,
            }) if instance == "core-hk"
        ));

        // '[' switches to older session (historical session pauses follow at line 0)
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::TailLogs {
                ref source,
                session_id: Some(ref sid),
                reset: true,
            }) if source == "core-hk" && sid == "s-prev"
        ));
        assert!(!is_following(&app));

        // ']' switches back to live session and resumes follow
        handle_key(&mut app, KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::TailLogs {
                ref source,
                session_id: None,
                reset: true,
            }) if source == "core-hk"
        ));
        assert!(is_following(&app));

        // 'y' copies latest line when following, or selected line when paused
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::CopyToClipboard { ref text, .. }) if text.contains("packet frame #4")
        ));

        handle_key(&mut app, KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::CopyToClipboard { ref text, .. }) if text.contains("hk-0")
        ));

        // 'C' clears visible display offset cleanly
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('C'), KeyModifiers::SHIFT));
        let (_, clear_off, vis) = visible_lines(&app);
        assert_eq!(clear_off, 5);
        assert!(vis.is_empty());

        // New appended line appears after clear marker
        app.apply_backend_event(BackendEvent::LogsAppended {
            source: "core-hk".into(),
            lines: vec!["[INFO] after clear".into()],
            reset: false,
        });
        let (_, _, vis_new) = visible_lines(&app);
        assert_eq!(vis_new, vec!["[INFO] after clear"]);

        // 'T' toggles TUI internal log
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('T'), KeyModifiers::SHIFT));
        assert!(app.tui_log_enabled);
        assert!(matches!(
            rx.try_recv(),
            Ok(UiCommand::ToggleTuiLog(true))
        ));
    }
}
