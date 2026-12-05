//! Workspace 1: Control (instances, mode, quick toggles, proxy groups & latency).
use crate::v2::{
    action::{KeyOutcome, UiCommand},
    i18n::tr,
    state::AppState,
    theme::{format_duration, format_rate},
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
    pub focused_pane: usize,
    pub selected_group: usize,
    pub selected_member: usize,
    pub selected_instance: usize,
}

const SHORTCUTS_ZH: &[(&str, &str)] = &[
    ("↑/↓", "选择"),
    ("Enter", "切换节点"),
    ("p", "测速"),
    ("R", "刷新"),
];
const SHORTCUTS_EN: &[(&str, &str)] = &[
    ("↑/↓", "Select"),
    ("Enter", "Switch"),
    ("p", "Probe"),
    ("R", "Refresh"),
];

pub fn captures_text_input(_app: &AppState) -> bool {
    false
}

pub fn render(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let lang = app.lang;
    let title = tr(lang, " 1 · 控制台 (Control) ", " 1 · Control ");
    let block = t.panel_block(title, true);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let active = app.active_instance_name().unwrap_or("-");
    let status = if app.is_running() {
        tr(lang, "运行中", "Running")
    } else {
        tr(lang, "已停止", "Stopped")
    };
    let groups_count = app.snapshot().map_or(0, |s| s.groups.len());
    let uptime = app
        .active_instance_ref()
        .map_or_else(|| "0s".into(), |r| format_duration(r.uptime));

    let lines = vec![
        Line::from(vec![
            Span::styled(tr(lang, "当前实例: ", "Active instance: "), t.muted_style()),
            Span::styled(active, t.accent_style()),
            Span::raw("  "),
            Span::styled(
                format!("[{status}]"),
                if app.is_running() {
                    t.badge_running()
                } else {
                    t.badge_stopped()
                },
            ),
            Span::raw("  "),
            Span::styled(format!("{} {uptime}", tr(lang, "运行时间", "Uptime")), t.muted_style()),
        ]),
        Line::from(vec![
            Span::styled(
                format!(
                    "{}: {}  |  ↑ {}  ↓ {}",
                    tr(lang, "策略组", "Proxy groups"),
                    groups_count,
                    format_rate(app.up_bps),
                    format_rate(app.down_bps)
                ),
                t.text_style(),
            ),
        ]),
        Line::raw(""),
        Line::styled(
            tr(
                lang,
                "Wave 2 将在此实现多实例控制台、策略组树与节点测速面板。",
                "Wave 2 workspace: multi-instance control, proxy groups, and latency probes.",
            ),
            t.muted_style(),
        ),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

pub fn handle_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    match key.code {
        KeyCode::Char('R') => {
            app.send(UiCommand::Refresh);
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
