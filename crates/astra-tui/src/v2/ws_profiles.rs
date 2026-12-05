//! Workspace 4: Profiles & Configs (instances, nodes, subscriptions, YAML/share import, inline/external editor).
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
    pub selected_instance: usize,
    pub selected_source: usize,
    pub selected_node: usize,
    pub filter_focused: bool,
}

const SHORTCUTS_ZH: &[(&str, &str)] = &[
    ("e", "内置编辑"),
    ("E", "外部编辑器"),
    ("i", "导入"),
    ("u", "更新订阅"),
    ("n", "新建实例"),
];
const SHORTCUTS_EN: &[(&str, &str)] = &[
    ("e", "Edit"),
    ("E", "$EDITOR"),
    ("i", "Import"),
    ("u", "Update subs"),
    ("n", "New profile"),
];

pub fn captures_text_input(app: &AppState) -> bool {
    app.profiles.filter_focused
}

pub fn render(app: &AppState, frame: &mut Frame<'_>, area: Rect) {
    let t = &app.theme;
    let lang = app.lang;
    let title = tr(lang, " 4 · 配置与节点 (Profiles) ", " 4 · Profiles & Nodes ");
    let block = t.panel_block(title, true);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let doc_info = match &app.loaded_doc {
        Some(doc) => format!("{} ({} bytes)", doc.path.display(), doc.text.len()),
        None => tr(lang, "未加载配置文档", "No document loaded").into(),
    };

    let lines = vec![
        Line::from(vec![
            Span::styled(tr(lang, "实例数量: ", "Instances: "), t.muted_style()),
            Span::styled(app.instances.len().to_string(), t.accent_style()),
            Span::raw("  |  "),
            Span::styled(tr(lang, "节点标签: ", "Node tags: "), t.muted_style()),
            Span::styled(app.node_tags.len().to_string(), t.text_style()),
        ]),
        Line::from(vec![
            Span::styled(tr(lang, "当前文档: ", "Document: "), t.muted_style()),
            Span::styled(doc_info, t.text_style()),
        ]),
        Line::raw(""),
        Line::styled(
            tr(
                lang,
                "Wave 2 将在此实现实例管理、节点源文件、订阅管理、分享链接/YAML 导入与编辑器入口。",
                "Wave 2 workspace: instance lifecycle, node files, subscriptions, import, and TOML/$EDITOR editing.",
            ),
            t.muted_style(),
        ),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

pub fn handle_key(app: &mut AppState, key: KeyEvent) -> KeyOutcome {
    match key.code {
        KeyCode::Char('e') => {
            if let Some(doc) = app.loaded_doc.clone() {
                app.open_text_editor(doc);
                return KeyOutcome::Handled;
            }
            if let Some(instance) = app.active_instance_name().map(str::to_owned) {
                app.send(UiCommand::LoadCoreDoc { instance });
            }
            KeyOutcome::Handled
        }
        KeyCode::Char('E') => {
            if let Some(doc) = app.loaded_doc.clone() {
                return KeyOutcome::OpenExternalEditor {
                    path: doc.path,
                    instance: doc.instance,
                    kind: doc.kind,
                };
            }
            KeyOutcome::Ignored
        }
        KeyCode::Char('R') => {
            if let Some(instance) = app.active_instance_name().map(str::to_owned) {
                app.send(UiCommand::LoadCoreDoc { instance });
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
