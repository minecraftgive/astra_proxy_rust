//! Workspace 2: Traffic (live connections, throughput sparkline, DNS & Fake-IP, network diagnostics).
use crate::v2::{
    action::{KeyOutcome, UiCommand},
    i18n::tr,
    state::AppState,
    theme::{format_bytes, format_rate},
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
    pub sub_tab: usize,
    pub selected_conn: usize,
    pub selected_dns: usize,
    pub filter_focused: bool,
}

const SHORTCUTS_ZH: &[(&str, &str)] = &[
    ("↑/↓", "选择"),
    ("x", "断开连接"),
    ("f", "Fake-IP 查询"),
    ("R", "刷新"),
];
const SHORTCUTS_EN: &[(&str, &str)] = &[
    ("↑/↓", "Select"),
    ("x", "Close conn"),
    ("f", "Fake-IP"),
    ("R", "Refresh"),
];

pub fn captures_text_input(app: &AppState) -> bool {
    app.traffic.filter_focused
}

pub fn render(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let lang = app.lang;
    let title = tr(lang, " 2 · 流量与连接 (Traffic) ", " 2 · Traffic & DNS ");
    let block = t.panel_block(title, true);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let (active_conns, total_up, total_down, dns_count) = match app.runtime.as_ref() {
        Some(rv) => (
            rv.snapshot.active,
            rv.snapshot.upload,
            rv.snapshot.download,
            rv.telemetry
                .as_ref()
                .and_then(|tel| tel.dns.as_ref())
                .map_or(0, |d| d.records.len()),
        ),
        None => (0, 0, 0, 0),
    };

    let lines = vec![
        Line::from(vec![
            Span::styled(
                format!("{}: {active_conns}", tr(lang, "活跃连接", "Active connections")),
                t.accent_style(),
            ),
            Span::raw("  |  "),
            Span::styled(
                format!(
                    "↑ {} ({})  ↓ {} ({})",
                    format_rate(app.up_bps),
                    format_bytes(total_up),
                    format_rate(app.down_bps),
                    format_bytes(total_down)
                ),
                t.text_style(),
            ),
        ]),
        Line::styled(
            format!("{}: {dns_count}", tr(lang, "DNS 查询记录", "DNS records")),
            t.muted_style(),
        ),
        Line::raw(""),
        Line::styled(
            tr(
                lang,
                "Wave 2 将在此实现连接列表、流量趋势图、DNS 日志、Fake-IP 反查与网络诊断。",
                "Wave 2 workspace: live connections, throughput history, DNS logs, Fake-IP, and network diagnostics.",
            ),
            t.muted_style(),
        ),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

pub fn handle_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    match key.code {
        KeyCode::Char('R') => {
            app.send(UiCommand::QueryNetworkState);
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
