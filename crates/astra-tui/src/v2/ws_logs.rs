//! Workspace 5: Logs & Telemetry (live log tailing, level filter, search, TUI log, internal metrics).
use crate::v2::{
    action::{KeyOutcome, UiCommand},
    i18n::tr,
    state::AppState,
};
use crossterm::event::{KeyCode, KeyEvent, MouseEvent};
use ratatui::{
    layout::Rect,
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
    Frame,
};

#[derive(Default, Debug)]
pub struct State {
    pub scroll: usize,
    pub follow: bool,
    pub search_focused: bool,
    pub paused: bool,
}

const SHORTCUTS_ZH: &[(&str, &str)] = &[
    ("/", "搜索"),
    ("Space", "暂停"),
    ("v", "日志级别"),
    ("T", "TUI日志"),
];
const SHORTCUTS_EN: &[(&str, &str)] = &[
    ("/", "Search"),
    ("Space", "Pause"),
    ("v", "Log level"),
    ("T", "TUI log"),
];

pub fn captures_text_input(app: &AppState) -> bool {
    app.logs.search_focused
}

pub fn render(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let lang = app.lang;
    let title = tr(lang, " 5 · 日志与监控 (Logs) ", " 5 · Logs & Telemetry ");
    let block = t.panel_block(title, true);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let lines = vec![
        Line::from(vec![
            Span::styled(tr(lang, "日志源: ", "Log source: "), t.muted_style()),
            Span::styled(app.log_source.as_deref().unwrap_or("-"), t.accent_style()),
            Span::raw("  |  "),
            Span::styled(tr(lang, "级别: ", "Level: "), t.muted_style()),
            Span::styled(app.log_level.as_str(), t.text_style()),
            Span::raw("  |  "),
            Span::styled(
                format!("{}: {}", tr(lang, "已缓存行", "Buffered lines"), app.log_lines.len()),
                t.muted_style(),
            ),
        ]),
        Line::raw(""),
        Line::styled(
            tr(
                lang,
                "Wave 2 将在此实现实时日志追踪、会话切换、级别/关键字过滤、TUI 活动日志与内核指标。",
                "Wave 2 workspace: live log tailing, session switcher, level/keyword filter, TUI logs, and metrics.",
            ),
            t.muted_style(),
        ),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

pub fn handle_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    match key.code {
        KeyCode::Char('T') => {
            let next = !app.tui_log_enabled;
            app.send(UiCommand::ToggleTuiLog(next));
            KeyOutcome::Handled
        }
        _ => KeyOutcome::Ignored,
    }
}

pub fn handle_mouse(_app: &mut AppState, _mouse: MouseEvent, _area: Rect) -> bool {
    false
}

pub fn shortcuts(app: &AppState) -> &'static [(&'static str, &'static str)] {
    match app.lang {
        crate::v2::i18n::Lang::En => SHORTCUTS_EN,
        _ => SHORTCUTS_ZH,
    }
}
