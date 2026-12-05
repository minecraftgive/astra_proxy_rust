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
    for height in [14, 10] {
        let mut terminal = Terminal::new(TestBackend::new(70, height)).unwrap();
        terminal.draw(|frame| ui.render_palette(frame)).unwrap();
        let visible = usize::from(ui.palette.as_ref().unwrap().viewport_height.get());
        // Popup reserves 2 rows breathing room, 2 border rows, and 2 header rows.
        assert_eq!(visible, usize::from(height - 6));
        let before = ui.palette.as_ref().unwrap().selected;
        press(&mut ui, KeyCode::PageDown);
        assert_eq!(ui.palette.as_ref().unwrap().selected, before + visible);
        press(&mut ui, KeyCode::PageUp);
        assert_eq!(ui.palette.as_ref().unwrap().selected, before);
    }
    // Tiny stress height renders safely without panicking.
    let mut terminal = Terminal::new(TestBackend::new(20, 6)).unwrap();
    terminal.draw(|frame| ui.render_palette(frame)).unwrap();
}

fn buffer_row(buf: &ratatui::buffer::Buffer, y: u16) -> String {
    let mut out = String::new();
    let mut x = buf.area.left();
    while x < buf.area.right() {
        let sym = buf[(x, y)].symbol();
        out.push_str(sym);
        x += crate::kit::text::width(sym).max(1) as u16;
    }
    out
}

fn buffer_screen(buf: &ratatui::buffer::Buffer) -> String {
    let mut out = String::new();
    for y in buf.area.top()..buf.area.bottom() {
        out.push_str(&buffer_row(buf, y));
        out.push('\n');
    }
    out
}

#[test]
fn page_bar_uses_three_tiers_and_aligns_hit_rects_across_breakpoints() {
    use ratatui::backend::TestBackend;
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let ui = profile_ui();

        // 80x24: Tier 2 — all 8 short labels fit.
        let mut t80 = Terminal::new(TestBackend::new(80, 24)).unwrap();
        t80.draw(|f| ui.render(f)).unwrap();
        let bar80 = buffer_row(t80.backend().buffer(), 2);
        for (i, short) in crate::client::navigation::PAGE_SHORT_NAMES
            .iter()
            .enumerate()
        {
            let expected = format!("{} {short}", i + 1);
            assert!(
                bar80.contains(&expected),
                "80x24 missing {expected}: {bar80}"
            );
        }
        for &(page, _) in &PAGES {
            let rect = ui
                .hits
                .borrow()
                .iter()
                .find_map(|(r, tgt)| matches!(tgt, Target::Page(p) if *p == page).then_some(*r))
                .expect("tab hit rect at 80x24");
            let label: String = (rect.left()..rect.right())
                .map(|x| t80.backend().buffer()[(x, rect.y)].symbol())
                .collect();
            let short = crate::client::navigation::PAGE_SHORT_NAMES[page];
            assert!(
                label.contains(short),
                "hit rect for page {page} did not cover {short}: {label:?}"
            );
        }

        // 120x36: Tier 1 — full labels for all tabs.
        let mut t120 = Terminal::new(TestBackend::new(120, 36)).unwrap();
        t120.draw(|f| ui.render(f)).unwrap();
        let bar120 = buffer_row(t120.backend().buffer(), 2);
        for (i, (_, title)) in PAGES.iter().enumerate() {
            let expected = format!(" {} {} ", i + 1, title);
            assert!(
                bar120.contains(&expected),
                "120x36 missing {expected}: {bar120}"
            );
        }

        // 70x24: Tier 3 — numbers only for inactive tabs, full label for active tab.
        let mut t70 = Terminal::new(TestBackend::new(70, 24)).unwrap();
        t70.draw(|f| ui.render(f)).unwrap();
        let bar70 = buffer_row(t70.backend().buffer(), 2);
        assert!(bar70.contains(" 1 Overview "), "{bar70}");
        assert!(
            !bar70.contains("Settings"),
            "inactive label should collapse at 70x24: {bar70}"
        );
        for &(page, _) in &PAGES {
            let rect = ui
                .hits
                .borrow()
                .iter()
                .find_map(|(r, tgt)| matches!(tgt, Target::Page(p) if *p == page).then_some(*r))
                .expect("tab hit rect at 70x24");
            let label: String = (rect.left()..rect.right())
                .map(|x| t70.backend().buffer()[(x, rect.y)].symbol())
                .collect();
            assert!(label.contains(&(page + 1).to_string()), "{label:?}");
        }
    });
}

#[test]
fn hint_line_styles_tab_as_key_and_translates_focus_chip() {
    use ratatui::backend::TestBackend;
    for (width, height) in [(80, 24), (140, 40)] {
        crate::i18n::with_language(crate::i18n::Language::English, || {
            let ui = profile_ui();
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|f| ui.render(f)).unwrap();
            let buf = terminal.backend().buffer();
            let hint_y = height - 2;
            let row = buffer_row(buf, hint_y);
            assert!(
                row.contains("[Content] Tab focus"),
                "{width}x{height}: {row}"
            );
            let tab_col = row.find("Tab").expect("Tab in hint row") as u16;
            for offset in 0..3 {
                let cell = &buf[(tab_col + offset, hint_y)];
                assert_eq!(
                    cell.fg,
                    crate::kit::theme::FOCUS,
                    "Tab key fg at {width}x{height}"
                );
                assert!(
                    cell.modifier.contains(Modifier::BOLD),
                    "Tab key must be BOLD at {width}x{height}"
                );
            }
            let bracket_col = row.find('[').unwrap() as u16;
            assert_eq!(buf[(bracket_col, hint_y)].fg, crate::kit::theme::FAINT);
            assert_eq!(buf[(bracket_col + 1, hint_y)].fg, MUTED);
        });
        crate::i18n::with_language(crate::i18n::Language::Simplified, || {
            let ui = profile_ui();
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|f| ui.render(f)).unwrap();
            let buf = terminal.backend().buffer();
            let hint_y = height - 2;
            let row = buffer_row(buf, hint_y);
            assert!(
                row.contains("[内容] Tab 切换焦点"),
                "{width}x{height}: {row}"
            );
            assert!(!row.contains("[Content]"), "{width}x{height}: {row}");
            assert!(
                !row.contains("F2 / Ctrl-K commands"),
                "{width}x{height}: {row}"
            );
        });
    }
}

#[test]
fn palette_highlights_query_matches_shows_count_headers_hints_and_breathing_room() {
    use ratatui::backend::TestBackend;
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = profile_ui();
        let mut pal = Palette::default();
        pal.insert("prox");
        ui.palette = Some(pal);
        let expected_count = ui.palette_matches().len();
        assert!(expected_count > 0);

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| ui.render(f)).unwrap();
        let buf = terminal.backend().buffer();
        let screen = buffer_screen(buf);

        // Title shows count, headers & bottom hints present.
        assert!(
            screen.contains(&format!("Commands · {expected_count}")),
            "{screen}"
        );
        assert!(
            screen.contains("Scope") && screen.contains("Command"),
            "{screen}"
        );
        assert!(
            screen.contains("Enter run") && screen.contains("Esc close"),
            "{screen}"
        );

        // Popup leaves >= 1 free row top and bottom at 80x24 (borders not on row 0 or row 23).
        assert!(
            !buffer_row(buf, 0).contains('╭'),
            "top row should be free of popup"
        );
        assert!(
            !buffer_row(buf, 23).contains('╰'),
            "bottom row should be free of popup"
        );

        // Matching substring "prox" / "Prox" is highlighted with Yellow background.
        let mut found_yellow_match = false;
        for y in 1..23 {
            let line = buffer_row(buf, y);
            if let Some(pos) = line.to_ascii_lowercase().find("prox") {
                if !line.contains('›') || y > 3 {
                    let col = crate::kit::text::width(&line[..pos]) as u16;
                    if (0..4).all(|dx| buf[(col + dx, y)].bg == Color::Yellow) {
                        found_yellow_match = true;
                        break;
                    }
                }
            }
        }
        assert!(
            found_yellow_match,
            "expected Yellow bg highlight for 'prox': {screen}"
        );

        // Empty query result shows Ctrl-U clear empty state.
        let mut empty_pal = Palette::default();
        empty_pal.insert("zzzz-no-such-command");
        ui.palette = Some(empty_pal);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| ui.render(f)).unwrap();
        let screen = buffer_screen(terminal.backend().buffer());
        assert!(
            screen.contains("No matching command") && screen.contains("Ctrl-U clear"),
            "{screen}"
        );
    });

    // zh-Hans palette has no English §7 chrome strings.
    crate::i18n::with_language(crate::i18n::Language::Simplified, || {
        let mut ui = profile_ui();
        ui.palette = Some(Palette::default());
        let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
        terminal.draw(|f| ui.render(f)).unwrap();
        let screen = buffer_screen(terminal.backend().buffer());
        assert!(
            screen.contains("范围") && screen.contains("命令") && screen.contains("按键"),
            "{screen}"
        );
        for forbidden in ["Enter run", "Tab list", "Esc close", "Right column"] {
            assert!(
                !screen.contains(forbidden),
                "unexpected English {forbidden}: {screen}"
            );
        }
    });
}

#[test]
fn confirm_popups_render_centered_rounded_panels_with_tone_borders_and_zh_translations() {
    use ratatui::backend::TestBackend;
    let cases = [
        (Prompt::Remove("core-a".into()), Color::Red),
        (
            Prompt::CloseAll {
                name: "core-a".into(),
                pid: Some(1),
            },
            Color::Red,
        ),
        (Prompt::Shutdown, Color::Red),
        (Prompt::Discard, Color::Red),
        (Prompt::QuitUnsaved, Color::Red),
        (
            Prompt::OverwriteConflict {
                scope: crate::client::editor::EditorScope::Config,
                path: None,
            },
            Color::Yellow,
        ),
        (Prompt::ForceStart("core-a".into()), Color::Yellow),
        (
            Prompt::ImportConfirm {
                text: String::new(),
                nodes_toml: None,
                routing_toml: None,
                notices: "draft warning".into(),
            },
            Color::Yellow,
        ),
        (
            Prompt::ElevateTun {
                name: "core-a".into(),
                pid: Some(1),
            },
            Color::Yellow,
        ),
    ];
    for (width, height) in [(70, 24), (80, 24), (120, 36), (140, 40)] {
        for (prompt, expected_border) in &cases {
            crate::i18n::with_language(crate::i18n::Language::English, || {
                let mut ui = profile_ui();
                ui.prompt(prompt.clone());
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|f| ui.render(f)).unwrap();
                let buf = terminal.backend().buffer();
                // Find the popup's rounded top-left corner with the expected tone color.
                let corner = (0..height).find_map(|y| {
                    (0..width).find_map(|x| {
                        let cell = &buf[(x, y)];
                        (cell.symbol() == "╭" && cell.fg == *expected_border).then_some((x, y))
                    })
                });
                let (cx, cy) = corner.unwrap_or_else(|| {
                    panic!(
                        "missing rounded border of color {expected_border:?} for {:?} at {width}x{height}",
                        prompt.title()
                    )
                });
                assert!(
                    cx > 0 && cy > 0,
                    "popup must be centered inside {width}x{height}"
                );
            });

            crate::i18n::with_language(crate::i18n::Language::Simplified, || {
                let mut ui = profile_ui();
                ui.prompt(prompt.clone());
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|f| ui.render(f)).unwrap();
                let screen = buffer_screen(terminal.backend().buffer());
                for forbidden in [
                    "y confirm",
                    "o overwrite",
                    "save & quit",
                    "discard & quit",
                    "Esc cancel",
                    "Unsaved changes",
                    "File changed on disk",
                ] {
                    assert!(
                        !screen.contains(forbidden),
                        "zh-Hans confirm leaked {forbidden} at {width}x{height}: {screen}"
                    );
                }
            });
        }
    }
    // Stress size renders without panic.
    let mut ui = profile_ui();
    ui.prompt(Prompt::QuitUnsaved);
    let mut terminal = Terminal::new(TestBackend::new(20, 6)).unwrap();
    terminal.draw(|f| ui.render(f)).unwrap();
}

#[test]
fn shell_profiles_rules_logs_render_matrix_and_empty_states() {
    use ratatui::backend::TestBackend;
    for language in [
        crate::i18n::Language::English,
        crate::i18n::Language::Simplified,
    ] {
        crate::i18n::with_language(language, || {
            for (width, height) in [(70, 24), (80, 24), (120, 36), (140, 40), (20, 6)] {
                // Empty Profiles shows empty_state copy.
                let mut empty_ui = Ui::new(Kind::Core);
                empty_ui.page = PROFILES;
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|f| empty_ui.render(f)).unwrap();
                if width >= 70 && height >= 24 {
                    let screen = buffer_screen(terminal.backend().buffer());
                    assert!(screen.contains(t("No profile yet.")), "{screen}");
                    assert!(
                        screen.contains(t("n new profile · : all commands")),
                        "{screen}"
                    );
                }

                // Profiles with active badge & reload pending, plus Rules and Logs pages.
                let mut ui = profile_ui();
                ui.rows[1].changed = true;
                for page in [OVERVIEW, PROFILES, RULES, LOGS] {
                    ui.page = page;
                    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                    terminal.draw(|f| ui.render(f)).unwrap();
                    if page == PROFILES && width >= 80 {
                        let screen = buffer_screen(terminal.backend().buffer());
                        assert!(screen.contains(&format!(" {} ", t("active"))), "{screen}");
                    }
                }
            }
        });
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
