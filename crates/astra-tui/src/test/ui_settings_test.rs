use super::*;
use ratatui::{backend::TestBackend, Terminal};

fn settings_ui() -> (Ui, tempdir::Dir) {
    let dir = tempdir::Dir::new();
    let mut ui = Ui::new();
    ui.load_preferences(dir.path().join(FILE));
    ui.navigate(shell::SETTINGS);
    (ui, dir)
}
mod tempdir {
    pub(super) struct Dir(std::path::PathBuf);
    impl Dir {
        pub(super) fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "astra-settings-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        pub(super) fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
fn press(ui: &mut Ui, code: KeyCode) {
    ui.key(event::KeyEvent::new(code, KeyModifiers::NONE));
}

fn terminal_candidate(id: &str, label: &str) -> crate::terminals::Candidate {
    crate::terminals::Candidate {
        id: id.into(),
        label: label.into(),
        executable: Some(std::path::PathBuf::from("installed-terminal")),
    }
}

#[test]
fn terminal_preference_defaults_to_auto_and_preserves_missing_selections() {
    let old: Preferences = serde_json::from_str(r#"{"mouse":false}"#).unwrap();
    assert_eq!(old.terminal, "auto");
    let (mut ui, dir) = settings_ui();
    assert!(ui.change_preferences(|p| p.terminal = "uninstalled-terminal".into()));
    let choices = ui.terminal_choices();
    assert_eq!(choices[0].id, "auto");
    assert_eq!(
        choices.iter().any(|choice| choice.id == "native"),
        cfg!(windows)
    );
    let selected = &choices[ui.setting_index(Field::Terminal)];
    assert_eq!(selected.id, "uninstalled-terminal");
    assert!(!selected.available);
    assert!(selected.label.contains(t("Unavailable")));
    assert_eq!(
        super::super::preferred_terminal(dir.path()),
        "uninstalled-terminal"
    );
    let before = ui.preferences.clone();
    ui.choose_setting(Field::Terminal, ui.setting_index(Field::Terminal));
    assert_eq!(ui.preferences, before);
    assert!(ui.message.contains(t(
        "This terminal is unavailable. Scan again or choose another terminal."
    )));
}

#[test]
fn terminal_picker_saves_ids_handles_escape_and_keeps_choice_on_save_failure() {
    let (mut ui, dir) = settings_ui();
    ui.terminals.candidates = vec![terminal_candidate("wezterm", "WezTerm")];
    let index = ui
        .terminal_choices()
        .iter()
        .position(|choice| choice.id == "wezterm")
        .unwrap();
    ui.settings_cursor = ALL_FIELDS
        .iter()
        .position(|field| *field == Field::Terminal)
        .unwrap();
    let page = ui.page;
    press(&mut ui, KeyCode::Tab);
    press(&mut ui, KeyCode::Enter);
    assert!(ui.terminals.picker.is_some());
    press(&mut ui, KeyCode::Tab);
    assert_eq!(
        ui.focus.region,
        focus::Region::Secondary,
        "dropdown owns local focus keys"
    );
    let selected = ui.terminals.picker.clone();
    press(&mut ui, KeyCode::Char('j'));
    assert_ne!(
        ui.terminals.picker, selected,
        "j advances dropdown cursor cleanly"
    );
    press(&mut ui, KeyCode::Char('k'));
    assert_eq!(
        ui.terminals.picker, selected,
        "k returns dropdown cursor to previous item"
    );
    press(&mut ui, KeyCode::Esc);
    assert!(ui.terminals.picker.is_none());
    assert_eq!(
        ui.page, page,
        "Escape closes the dropdown before page history"
    );
    press(&mut ui, KeyCode::Enter);
    press(&mut ui, KeyCode::End);
    press(&mut ui, KeyCode::Tab);
    press(&mut ui, KeyCode::Enter);
    assert_eq!(ui.preferences.terminal, "wezterm");
    assert!(ui.terminals.picker.is_none());
    assert_eq!(load(&dir.path().join(FILE)).0.terminal, "wezterm");
    // Save failures must keep both the displayed and persisted choice intact.
    ui.overlays.preferences_path = Some(dir.path().to_owned());
    ui.choose_setting(Field::Terminal, 0);
    assert_eq!(ui.preferences.terminal, "wezterm");
    assert_eq!(ui.setting_index(Field::Terminal), index);
    assert!(ui
        .message
        .contains(t("Cannot save preferences: {}").split("{}").next().unwrap()));
    press(&mut ui, KeyCode::Char('r'));
    assert!(ui.terminals.pending);
    assert_eq!(ui.preferences.terminal, "wezterm");
}

#[tokio::test]
async fn terminal_scanning_runs_on_entry_and_refresh_preserves_saved_id() {
    let (mut ui, _dir) = settings_ui();
    assert!(ui.poll_terminal_scan().await);
    assert!(ui.terminals.inside_settings);
    assert!(!ui.terminals.pending);
    // Complete the bounded PATH scan before substituting a deterministic result.
    ui.terminals.scan.take().unwrap().await.unwrap();
    assert!(
        !ui.poll_terminal_scan().await,
        "polling does not scan every frame"
    );
    ui.preferences.terminal = "wezterm".into();
    ui.terminals.scan = Some(tokio::spawn(async {
        vec![terminal_candidate("alacritty", "Alacritty")]
    }));
    while !ui.terminals.scan.as_ref().unwrap().is_finished() {
        tokio::task::yield_now().await;
    }
    assert!(ui.poll_terminal_scan().await);
    assert_eq!(ui.preferences.terminal, "wezterm");
    assert!(!ui.terminal_choices()[ui.setting_index(Field::Terminal)].available);
    assert!(!ui.poll_terminal_scan().await);
    ui.page = shell::OVERVIEW;
    assert!(!ui.poll_terminal_scan().await);
    ui.page = shell::SETTINGS;
    assert!(
        ui.poll_terminal_scan().await,
        "returning to settings scans again"
    );
    ui.terminals.scan.take().unwrap().await.unwrap();
}

#[test]
fn terminal_dropdown_renders_and_mouse_selects_only_visible_choices() {
    let (mut ui, _dir) = settings_ui();
    ui.terminals.candidates = vec![terminal_candidate("wezterm", "WezTerm")];
    ui.open_terminal_picker();
    let index = ui
        .terminal_choices()
        .iter()
        .position(|choice| choice.id == "wezterm")
        .unwrap();
    let mut terminal = Terminal::new(TestBackend::new(110, 40)).unwrap();
    terminal.draw(|frame| ui.render(frame)).unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(text.contains("WezTerm"));
    let rect = ui
        .hits
        .borrow()
        .iter()
        .find_map(|(rect, target)| match target {
            Target::Setting(_, Some(choice)) if *choice == index => Some(*rect),
            _ => None,
        })
        .unwrap();
    ui.mouse(event::MouseEvent {
        kind: event::MouseEventKind::Down(event::MouseButton::Left),
        column: rect.x,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(ui.preferences.terminal, "wezterm");
    assert!(ui.terminals.picker.is_none());
}

#[test]
fn keys_change_apply_and_persist_preferences() {
    let (mut ui, dir) = settings_ui();
    press(&mut ui, KeyCode::Tab);
    let motion_row = ALL_FIELDS.iter().position(|f| *f == Field::Motion).unwrap();
    for _ in 0..motion_row {
        press(&mut ui, KeyCode::Down);
    }
    press(&mut ui, KeyCode::Right);
    assert_eq!(ui.preferences.motion, MotionMode::Reduced);
    assert_eq!(ui.motion_mode(), MotionMode::Reduced);
    let mouse_row = ALL_FIELDS.iter().position(|f| *f == Field::Mouse).unwrap();
    for _ in motion_row..mouse_row {
        press(&mut ui, KeyCode::Down);
    }
    press(&mut ui, KeyCode::Enter);
    assert_eq!(ui.mouse_request, Some(false));
    let saved = Preferences {
        motion: MotionMode::Reduced,
        mouse: false,
        ..Default::default()
    };
    let (loaded, error) = load(&dir.path().join(FILE));
    assert!(error.is_none());
    assert_eq!(loaded, saved);
    // Delete restores the default of the selected row.
    press(&mut ui, KeyCode::Delete);
    assert!(ui.preferences.mouse);
    assert_eq!(ui.page, shell::SETTINGS, "keys stay on the page");
}
#[test]
fn page_renders_at_any_size_and_choices_are_clickable() {
    let (ui, _dir) = settings_ui();
    for (width, height) in [(30, 8), (80, 24), (140, 40)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| ui.render(f)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        let compact = text.replace(' ', "");
        assert!(
            compact.contains("Settings") || compact.contains("设置"),
            "{width}x{height}: {text}"
        );
    }
    let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
    terminal.draw(|f| ui.render(f)).unwrap();
    assert!(ui
        .hits
        .borrow()
        .iter()
        .any(|(_, hit)| matches!(hit, Target::Setting(1, Some(5)))));
}
#[test]
fn accent_and_language_choices_apply() {
    let (mut ui, _dir) = settings_ui();
    ui.click_setting(1, Some(2));
    assert_eq!(ui.preferences.accent, Accent::Green);
    crate::i18n::with_language(crate::i18n::Language::English, || {
        assert_eq!(Field::Language.choice_label(2), "简体中文");
    });
}

#[test]
fn settings_draws_section_and_description_rules_and_rounded_terminal_picker() {
    use crate::i18n::{with_language, Language};
    for language in [Language::English, Language::Simplified] {
        with_language(language, || {
            let (mut ui, _dir) = settings_ui();
            ui.terminals.candidates = vec![terminal_candidate("wezterm", "WezTerm")];
            for (width, height) in [(70, 24), (80, 24), (120, 36), (140, 40), (24, 8)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|f| ui.render(f)).unwrap();
                let text: String = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|c| c.symbol())
                    .collect();
                if width >= 70 && height >= 24 {
                    assert!(
                        text.contains("───"),
                        "missing rule lines at {width}x{height}"
                    );
                }
            }
            // Click target for Accent choice 2 (Green) hits the exact rendered chip.
            let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
            terminal.draw(|f| ui.render(f)).unwrap();
            let rect = ui
                .hits
                .borrow()
                .iter()
                .find_map(|(rect, hit)| matches!(hit, Target::Setting(1, Some(2))).then_some(*rect))
                .expect("Accent choice hit target");
            let buf = terminal.backend().buffer();
            let mut hit_text = String::new();
            let mut x = rect.x;
            while x < rect.right() {
                let sym = buf[(x, rect.y)].symbol();
                hit_text.push_str(sym);
                x += crate::kit::text::width(sym).max(1) as u16;
            }
            assert!(
                hit_text.contains(Field::Accent.choice_label(2)),
                "hit rect {rect:?} covered {hit_text:?}"
            );

            // Terminal picker renders as centered rounded Panel with hints.
            ui.open_terminal_picker();
            let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
            terminal.draw(|f| ui.render(f)).unwrap();
            let buf = terminal.backend().buffer();
            let mut picker_text = String::new();
            for y in 0..buf.area.height {
                let mut x = 0;
                while x < buf.area.width {
                    let sym = buf[(x, y)].symbol();
                    picker_text.push_str(sym);
                    x += crate::kit::text::width(sym).max(1) as u16;
                }
            }
            assert!(picker_text.contains("╭") && picker_text.contains("╰"));
            assert!(picker_text.contains("WezTerm"));
            assert!(picker_text.contains(t("Terminal")));
        });
    }
}

#[test]
fn settings_layout_editor_toggles_reorders_resets_and_persists() {
    use crate::client::layout::{ModuleId, PageId, UiLayout};

    let (mut ui, dir) = settings_ui();
    let prefs_path = dir.path().join(FILE);

    // Select category 6 (界面布局 / Layout) in the left pane and enter right pane.
    for _ in 0..LAYOUT_CATEGORY_INDEX {
        ui.key(event::KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    assert_eq!(ui.settings_category, LAYOUT_CATEGORY_INDEX);
    ui.key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(ui.pane_focus, crate::client::navigation::PaneFocus::Right);

    // Render layout editor and verify key sections appear.
    let mut terminal = Terminal::new(TestBackend::new(130, 36)).unwrap();
    terminal.draw(|f| ui.render(f)).unwrap();
    let buf = terminal.backend().buffer();
    let mut screen = String::new();
    for y in 0..buf.area.height {
        let mut x = 0;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            screen.push_str(sym);
            x += crate::kit::text::width(sym).max(1) as u16;
        }
        screen.push('\n');
    }
    assert!(screen.contains("界面布局"), "{screen}");
    assert!(screen.contains("导航页面"), "{screen}");

    // Move to 2nd page (Proxies) and toggle visibility off with Space.
    ui.key(event::KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    ui.key(event::KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    assert!(!ui.preferences.layout.page(PageId::Proxies).unwrap().visible);

    // Reorder Proxies up with Alt+Up -> swaps with Home (index 0).
    ui.key(event::KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert_eq!(ui.preferences.layout.pages[0].id, PageId::Proxies);
    assert_eq!(ui.preferences.layout.pages[1].id, PageId::Home);

    // Reorder Proxies back down with ']'.
    ui.key(event::KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
    assert_eq!(ui.preferences.layout.pages[0].id, PageId::Home);
    assert_eq!(ui.preferences.layout.pages[1].id, PageId::Proxies);

    // Verify changes persisted immediately to disk.
    let (reloaded, _) = load(&prefs_path);
    assert!(!reloaded.layout.page(PageId::Proxies).unwrap().visible);

    // Toggle TopHosts module off via layout editor cursor (7 pages + 3 Home modules = index 10).
    ui.settings_view.layout_cursor = 7 + 3; // Status(7), Kpi(8), TrafficChart(9), TopHosts(10)
    ui.key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(!ui.preferences.layout.is_module_visible(PageId::Home, ModuleId::TopHosts));

    // Reset layout to defaults with 'R' and verify persistence.
    ui.key(event::KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT));
    assert_eq!(ui.preferences.layout, UiLayout::default());
    let (reloaded_after_reset, _) = load(&prefs_path);
    assert_eq!(reloaded_after_reset.layout, UiLayout::default());
}
