use super::*;

fn profile_ui() -> Ui {
    let mut ui = Ui::new(Kind::Core);
    for (name, kind) in [
        ("core-a", Kind::Core),
        ("core-b", Kind::Core),
        ("server-a", Kind::Server),
        ("server-b", Kind::Server),
    ] {
        ui.rows.push(Row {
            instance: Instance {
                name: name.into(),
                kind,
                config: format!("{name}.toml").into(),
            },
            pid: None,
            state: "Stopped".into(),
            uptime: 0,
            changed: false,
        });
    }
    ui.active_profile = Some("core-b".into());
    ui
}

fn press(ui: &mut Ui, code: KeyCode) -> Input {
    ui.key(event::KeyEvent::new(code, KeyModifiers::NONE))
}

#[test]
fn palette_toggles_search_and_list_focus_and_invokes_create_commands() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = profile_ui();
        press(&mut ui, KeyCode::F(2));
        assert!(ui.palette.is_some());
        assert_eq!(ui.palette.as_ref().unwrap().focus, PaletteFocus::Search);
        press(&mut ui, KeyCode::Tab);
        assert_eq!(ui.palette.as_ref().unwrap().focus, PaletteFocus::List);
        press(&mut ui, KeyCode::Tab);
        assert_eq!(ui.palette.as_ref().unwrap().focus, PaletteFocus::Search);
        ui.palette.as_mut().unwrap().insert("New server");
        let matches = ui.palette_matches();
        assert!(!matches.is_empty());
        press(&mut ui, KeyCode::Enter);
        assert!(ui.palette.is_none());
        assert!(matches!(ui.prompt, Some(Prompt::AddName(Kind::Server))));
    });
}

#[test]
fn palette_page_keys_follow_visible_rows_after_resize() {
    use ratatui::backend::TestBackend;
    let mut ui = profile_ui();
    ui.palette = Some(Palette::default());
    for height in [10, 6] {
        let mut terminal = Terminal::new(TestBackend::new(70, height)).unwrap();
        terminal.draw(|frame| ui.render_palette(frame)).unwrap();
        let visible = usize::from(ui.palette.as_ref().unwrap().viewport_height.get());
        assert_eq!(visible, usize::from(height - 4));
        let before = ui.palette.as_ref().unwrap().selected;
        press(&mut ui, KeyCode::PageDown);
        assert_eq!(ui.palette.as_ref().unwrap().selected, before + visible);
        press(&mut ui, KeyCode::PageUp);
        assert_eq!(ui.palette.as_ref().unwrap().selected, before);
    }
}

#[test]
fn multilingual_columns_keep_the_shortcut_column_inside_the_popup() {
    for width in [0, 1, 9, 24, 51] {
        for text in ["通用", "Command palette", "右列为本页可直接使用的按键"] {
            assert_eq!(Line::from(palette_column(text, width)).width(), width);
        }
    }
    let line = Line::from(vec![
        Span::raw(palette_column("通用", 9)),
        Span::raw(palette_column("命令面板", 51)),
        Span::raw(" "),
        Span::raw(palette_column("Ctrl-K / F2", 11)),
    ]);
    assert_eq!(line.width(), 72);
}
