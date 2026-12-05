//! Workspace 3: Routing (rules table, rule-sets, route tester / ExplainRoute, routing TOML editor).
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
    pub selected_rule: usize,
    pub editing_query: bool,
}

const SHORTCUTS_ZH: &[(&str, &str)] = &[
    ("↑/↓", "选择规则"),
    ("e", "编辑路由"),
    ("t", "测试匹配"),
    ("R", "重载"),
];
const SHORTCUTS_EN: &[(&str, &str)] = &[
    ("↑/↓", "Select rule"),
    ("e", "Edit routing"),
    ("t", "Test route"),
    ("R", "Reload"),
];

pub fn captures_text_input(app: &AppState) -> bool {
    app.routing.editing_query
}

pub fn render(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let lang = app.lang;
    let title = tr(lang, " 3 · 路由与规则 (Routing) ", " 3 · Routing & Rules ");
    let block = t.panel_block(title, true);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let doc_info = match &app.routing_doc {
        Some(doc) => format!("{} ({} bytes)", doc.path.display(), doc.text.len()),
        None => app
            .routing_doc_error
            .clone()
            .unwrap_or_else(|| tr(lang, "尚未加载路由文件", "Routing document not loaded").into()),
    };

    let lines = vec![
        Line::from(vec![
            Span::styled(tr(lang, "路由配置: ", "Routing config: "), t.muted_style()),
            Span::styled(doc_info, t.text_style()),
        ]),
        Line::raw(""),
        Line::styled(
            tr(
                lang,
                "Wave 2 将在此实现规则列表、规则集、路由匹配仿真 (ExplainRoute) 与规则编辑器。",
                "Wave 2 workspace: routing rules, rule-sets, ExplainRoute simulator, and rule editor.",
            ),
            t.muted_style(),
        ),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

pub fn handle_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    match key.code {
        KeyCode::Char('R') => {
            if let Some(instance) = app.active_instance_name().map(str::to_owned) {
                app.send(UiCommand::LoadRoutingDoc { instance });
            }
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
