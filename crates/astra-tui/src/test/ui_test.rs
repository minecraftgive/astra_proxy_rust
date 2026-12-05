use super::*;
fn key(c: char) -> event::KeyEvent {
    event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

#[tokio::test]
async fn nettools_shortcuts_precede_global_navigation_but_not_overlays() {
    let mut ui = sample_ui(false);
    let mut diagnostics = crate::client::diagnostics::View::start(
        std::path::Path::new("unused-nettools-dispatch.sock"),
        "proxy".into(),
    );
    if let Some(task) = diagnostics.task.take() {
        task.abort();
    }
    diagnostics.receiver = None;
    diagnostics.open_tools();
    ui.overlays.diagnostics = Some(diagnostics);
    let page = ui.page;
    let ctrl = |code| event::KeyEvent::new(code, KeyModifiers::CONTROL);
    // Former page chords are inert on the simplified page.
    assert!(matches!(ui.key(ctrl(KeyCode::Char('p'))), Input::Idle));
    assert_eq!(ui.page, page);
    assert!(ui.palette.is_none());
    ui.key(ctrl(KeyCode::Char('d')));
    assert!(!ui
        .overlays
        .diagnostics
        .as_ref()
        .unwrap()
        .tools
        .as_ref()
        .unwrap()
        .running());
    for n in 1..=12 {
        assert!(matches!(press(&mut ui, KeyCode::F(n)), Input::Idle));
    }
    assert!(ui.palette.is_none());
    assert!(ui.help_scroll.is_none());
    assert!(ui.overlays.monitor.is_none());
    assert!(!ui.client.tasks.showing_details());
    assert!(ui.tui_viewer.is_none());
    // The palette is above NetTool, so its global F1 keeps its original meaning.
    ui.key(ctrl(KeyCode::Char('k')));
    assert!(ui.palette.is_some());
    ui.key(key('x'));
    press(&mut ui, KeyCode::F(1));
    assert!(ui.help_scroll.is_some());
    assert!(ui.overlays.diagnostics.as_ref().unwrap().tools.is_some());
}

fn sample_ui(running: bool) -> Ui {
    let mut ui = Ui::new(Kind::Core);
    // Instance-level shortcuts live on the Profiles page.
    ui.page = PROFILES;
    ui.rows = vec![
        Row {
            instance: Instance {
                name: "proxy".into(),
                kind: Kind::Core,
                config: "/configs/proxy.toml".into(),
            },
            pid: running.then_some(42),
            state: if running { "Running" } else { "Stopped" }.into(),
            uptime: 610,
            changed: false,
        },
        Row {
            instance: Instance {
                name: "server".into(),
                kind: Kind::Server,
                config: "/configs/server.toml".into(),
            },
            pid: None,
            state: "Stopped".into(),
            uptime: 0,
            changed: false,
        },
    ];
    ui.overlays.details_supported = true;
    ui.details.insert(
        "proxy".into(),
        InstanceDetails {
            modes: vec!["Rules".into(), "TUN".into()],
            listeners: vec!["SOCKS5 127.0.0.1:1080".into()],
            outbounds: vec!["edge".into()],
            rules: 12,
            log_level: LogLevel::Route,
            ..InstanceDetails::default()
        },
    );
    ui
}
fn press(ui: &mut Ui, code: KeyCode) -> Input {
    ui.key(event::KeyEvent::new(code, KeyModifiers::NONE))
}
fn import_ui() -> Ui {
    let mut ui = sample_ui(false);
    ui.editor = Some(Editor::new("proxy".into(), "auto_start=true\n".into()).with_kind(Kind::Core));
    ui
}
#[test]
fn operation_status_defaults_to_latest_line() {
    let mut ui = sample_ui(true);
    ui.operation_steps = vec!["first".into(), "latest".into()];
    assert_eq!(ui.operation_text(), "latest");
    assert_eq!(ui.operation_text().lines().count(), 1);
    ui.message = "new result".into();
    ui.operation_result = Some("old result".into());
    assert_eq!(ui.operation_text(), "new result");
}
#[test]
fn help_is_context_specific_and_popups_fit_content_and_small_terminals() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let running = sample_ui(true).command_help();
        let stopped = sample_ui(false).command_help();
        assert!(running.contains("Disconnect profile") && !running.contains("Connect profile"));
        assert!(stopped.contains("Connect profile") && stopped.contains("Not running"));
        assert!(
            running.contains("F2")
                && running.contains("All other actions are in the command palette")
        );
        for (w, h) in [(10, 5), (30, 12), (80, 24)] {
            let area = ratatui::layout::Rect::new(0, 0, w, h);
            let popup = crate::help::popup(area, &running);
            assert!(popup.right() <= w && popup.bottom() <= h);
        }
    });
}
#[test]
fn help_overlay_preserves_state_and_does_not_capture_question_marks_in_inputs() {
    let mut ui = sample_ui(true);
    let selected = ui.selected_profile;
    assert!(matches!(ui.key(key('?')), Input::Idle));
    assert_eq!(ui.help_scroll, Some(0));
    assert!(matches!(press(&mut ui, KeyCode::Down), Input::Idle));
    assert_eq!(ui.help_scroll, Some(1));
    assert_eq!(ui.selected_profile, selected);
    ui.key(key('?'));
    assert!(ui.help_scroll.is_none());
    ui.prompt(Prompt::AddName(Kind::Core));
    ui.key(key('?'));
    assert!(ui.help_scroll.is_none());
    assert_eq!(ui.input, "?");
    ui.prompt = None;
    ui.key(key('?'));
    use ratatui::{backend::TestBackend, Terminal};
    for language in [
        crate::i18n::Language::English,
        crate::i18n::Language::Simplified,
        crate::i18n::Language::Traditional,
    ] {
        crate::i18n::with_language(language, || {
            for (width, height) in [(100, 30), (36, 12), (12, 7)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|frame| ui.render(frame)).unwrap();
            }
        });
    }
    ui.key(event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(ui.help_scroll.is_none());
}
#[test]
fn profiles_list_navigation_supports_vim_keys_and_keeps_prompt_text_intact() {
    let mut ui = sample_ui(false);
    let mut second = ui.rows[0].clone();
    second.instance.name = "second".into();
    ui.rows.insert(1, second);
    ui.key(key('j'));
    assert_eq!(ui.selected_profile, 1);
    ui.key(key('k'));
    assert_eq!(ui.selected_profile, 0);
    ui.key(key('G'));
    assert_eq!(ui.selected_profile, 2);
    ui.key(key('g'));
    ui.key(key('g'));
    assert_eq!(ui.selected_profile, 0);
    press(&mut ui, KeyCode::Down);
    assert_eq!(ui.selected_profile, 1);
    press(&mut ui, KeyCode::Up);
    assert_eq!(ui.selected_profile, 0);
    press(&mut ui, KeyCode::End);
    assert_eq!(ui.selected_profile, 2);
    press(&mut ui, KeyCode::Home);
    assert_eq!(ui.selected_profile, 0);
    ui.prompt(Prompt::AddName(Kind::Core));
    for ch in "hjklgg:".chars() {
        ui.key(key(ch));
    }
    assert_eq!(ui.input, "hjklgg:");
}
#[test]
fn diagnostics_are_only_offered_for_core_instances_and_supported_managers() {
    let mut ui = sample_ui(false);
    ui.details.get_mut("proxy").unwrap().diagnostics_supported = true;
    assert!(ui
        .operations()
        .iter()
        .any(|op| matches!(op, Operation::Diagnostics)));
    assert!(
        matches!(ui.operation(Operation::Diagnostics), Input::Run(Action::Diagnostics(name), None) if name == "proxy")
    );
    ui.details.get_mut("proxy").unwrap().diagnostics_supported = false;
    assert!(matches!(ui.operation(Operation::Diagnostics), Input::Idle));
    assert_eq!(ui.message, "Restart manager to enable diagnostics");
    ui.selected_profile = 1;
    assert!(!ui
        .operations()
        .iter()
        .any(|op| matches!(op, Operation::Diagnostics)));
    assert!(matches!(ui.operation(Operation::Diagnostics), Input::Idle));
}
#[tokio::test]
#[ignore = "requires freshly built core binaries"]
async fn live_rule_query_keeps_draft_and_explains_rule_set_toggle() {
    let fixture = crate::import::tests::Fixture::new();
    let home = fixture.0.join("query-manager");
    let socket = home.join("management.sock");
    let bin = crate::manager::test_binaries();
    let manager = tokio::spawn(crate::manager::serve(home, bin));
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let text = "auto_start=false\nsocks5_listen='127.0.0.1:0'\n".to_string();
    let routing_text = "default_action='direct'\n[[rules]]\nkind='rule_set'\nvalue='sites'\naction='block'\n[rule_sets.sites]\nbehavior='domain'\npayload=['+.example.test']\n".to_string();
    let path = fixture.write("query-core.toml", &text);
    fixture.write("query-core.routing.toml", &routing_text);
    crate::client::protocol::execute(
        &socket,
        crate::client::protocol::v2::Command::Add {
            name: "core".into(),
            kind: astra_model::CoreKind::Core,
            config: path,
        },
    )
    .await
    .unwrap();
    crate::client::protocol::execute(
        &socket,
        crate::client::protocol::v2::Command::Start {
            instance: "core".into(),
        },
    )
    .await
    .unwrap();
    let mut ui = Ui::new(Kind::Core);
    ui.kind = Kind::Core;
    ui.page = shell::RULES;
    ui.execute(&socket, Action::List, None).await;
    ui.key(key('t'));
    assert!(matches!(ui.prompt, Some(Prompt::Explain(_))));
    ui.paste("a.example.test:443 tcp");
    let Input::Run(action, origin) = press(&mut ui, KeyCode::Enter) else {
        panic!("query action");
    };
    ui.execute(&socket, action, origin.map(|origin| *origin))
        .await;
    let report = &ui.overlays.explanation.as_ref().unwrap().report;
    assert_eq!(report.action, astra_model::RouteAction::Block);
    assert!(report.path.starts_with("rules[1] -> rule_set(\"sites\")"));
    assert_eq!(
        report.condition,
        Some(("domain_suffix".into(), "example.test".into()))
    );
    let previous_revision = report.revision;
    press(&mut ui, KeyCode::Esc);
    let draft = routing_text.replace("default_action='direct'", "default_action='proxy:unsaved'");
    ui.rule_editor = Some(Editor::new_routing("core".into(), draft.clone()));
    ui.key(event::KeyEvent::new(
        KeyCode::Char('t'),
        KeyModifiers::CONTROL,
    ));
    ui.paste("unmatched.test");
    let Input::Run(action, origin) = press(&mut ui, KeyCode::Enter) else {
        panic!("draft query");
    };
    ui.execute(&socket, action, origin.map(|origin| *origin))
        .await;
    assert_eq!(
        ui.overlays
            .explanation
            .as_ref()
            .unwrap()
            .report
            .default_action,
        "direct"
    );
    assert_eq!(ui.rule_editor.as_ref().unwrap().text(), draft);
    press(&mut ui, KeyCode::Esc);
    crate::client::protocol::save_routing_document(
        &socket,
        "core".into(),
        routing_text.clone(),
        routing_text.replace("behavior='domain'", "enabled=false\nbehavior='domain'"),
    )
    .await
    .unwrap();
    ui.execute(&socket, Action::List, None).await;
    let details = ui.details.get("core").unwrap();
    let report = crate::client::core_link::explain_route(
        details.control_socket.as_deref().unwrap(),
        ui.rows[0].pid,
        details.boot_id.as_deref(),
        crate::explanation::request("a.example.test").unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(report.action, astra_model::RouteAction::Direct);
    assert_eq!(report.path, "default_action");
    assert!(report.revision > previous_revision);
    crate::client::protocol::execute(&socket, crate::client::protocol::v2::Command::Shutdown)
        .await
        .unwrap();
    manager.await.unwrap().unwrap();
}
#[tokio::test]
#[ignore = "requires freshly built core binaries"]
async fn live_rule_editor_completes_a_core_node_and_saves_valid_action() {
    let fixture = crate::import::tests::Fixture::new();
    let home = fixture.0.join("manager");
    let socket = home.join("management.sock");
    let bin = crate::manager::test_binaries();
    let manager = tokio::spawn(crate::manager::serve(home, bin));
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let path = fixture.write("core.toml", "auto_start=false\nsocks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='socks5'\ntag='east-node'\nserver='127.0.0.1:1081'\nusername='test-user'\npassword='do-not-show'\n");
    fixture.write("core.routing.toml", "default_action='direct'\n");
    crate::client::protocol::execute(
        &socket,
        crate::client::protocol::v2::Command::Add {
            name: "core".into(),
            kind: astra_model::CoreKind::Core,
            config: path,
        },
    )
    .await
    .unwrap();
    let mut ui = Ui::new(Kind::Core);
    ui.kind = Kind::Core;
    ui.execute(&socket, Action::List, None).await;
    let Input::Run(read_routing, None) = ui.navigate(shell::RULES) else {
        panic!("expected ReadRouting on entering Rules");
    };
    assert!(matches!(read_routing, Action::ReadRouting(ref name) if name == "core"));
    ui.execute(&socket, read_routing, None).await;
    assert!(!ui.overlays.operation_failed);
    let editor = ui.rule_editor.as_mut().unwrap();
    let doc = editor.document().unwrap();
    editor.focus_field(&doc, &[], "default_action");
    editor
        .key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    editor.paste("eas");
    editor
        .key(event::KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    editor
        .key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let text = editor.text();
    assert!(!text.contains("do-not-show"));
    assert_eq!(
        toml::from_str::<toml::Value>(&text).unwrap()["default_action"].as_str(),
        Some("proxy:east-node")
    );
    let Input::Run(save, _) = ui.key(event::KeyEvent::new(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
    )) else {
        panic!("save");
    };
    assert!(matches!(save, Action::SaveRouting { .. }));
    ui.execute(&socket, save, None).await;
    assert!(!ui.overlays.operation_failed);
    let saved = crate::client::protocol::routing_document(&socket, "core".into())
        .await
        .unwrap();
    assert_eq!(
        toml::from_str::<toml::Value>(&saved).unwrap()["default_action"].as_str(),
        Some("proxy:east-node")
    );
    crate::client::protocol::execute(&socket, crate::client::protocol::v2::Command::Shutdown)
        .await
        .unwrap();
    manager.await.unwrap().unwrap();
}
#[test]
fn profiles_and_rules_pages_search() {
    let mut ui = sample_ui(true);
    ui.key(key('/'));
    for c in "server".chars() {
        ui.key(key(c));
    }
    press(&mut ui, KeyCode::Enter);
    assert_eq!(ui.selected_profile, 1);
    assert_eq!(ui.selected().unwrap().instance.name, "server");
    // The previous query is prefilled; Enter wraps back through the unified list.
    ui.key(key('/'));
    assert_eq!(ui.input, "server");
    ui.key(key('p'));
    ui.key(key('r'));
    ui.key(key('o'));
    press(&mut ui, KeyCode::Enter);
    assert_eq!(ui.selected().unwrap().instance.name, "proxy");
    // On Rules, navigating loads the active core's routing rules and / opens search directly in rule_editor.
    ui.kind = Kind::Core;
    assert!(matches!(
        ui.navigate(shell::RULES),
        Input::Run(Action::ReadRouting(ref name), None) if name == "proxy"
    ));
    assert!(matches!(
        ui.key(key('/')),
        Input::Run(Action::ReadRouting(ref name), None) if name == "proxy"
    ));
    assert!(ui.overlays.search_on_open);
    ui.apply_operation(
        crate::client::operations::JobResult::RoutingDocument {
            prepared: crate::client::operations::OperationInput::capture(&ui).prepare_routing(
                "proxy".into(),
                "default_action='direct'\n[[rules]]\nkind='domain_suffix'\nvalue='blocked.test'\naction='block'\n"
                    .into(),
            ),
        },
        &Action::ReadRouting("proxy".into()),
        crate::client::operations::ApplyContext {
            same: true,
            log_target_current: true,
            background: false,
        },
    );
    assert!(ui.editor.is_none());
    assert!(!ui.rule_editor.as_ref().unwrap().browsing());
    assert!(!ui.overlays.search_on_open);
}
#[test]
fn editor_search_takes_every_key_until_closed() {
    let mut ui = sample_ui(false);
    let draft = "auto_start=false\n[[outbounds]]\ntag='a'\nkind='socks5'\nserver='127.0.0.1:1081'\n[[outbounds]]\ntag='b'\nkind='socks5'\nserver='127.0.0.1:1082'\n";
    ui.editor = Some(Editor::new("proxy".into(), draft.into()).with_kind(Kind::Core));
    for open in [
        key('/'),
        event::KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
    ] {
        ui.key(open);
        assert!(!ui.editor.as_ref().unwrap().browsing());
        // Page numbers, : and q are query text here, not shortcuts.
        for c in "6:q".chars() {
            assert!(matches!(ui.key(key(c)), Input::Idle));
        }
        assert_eq!(ui.page, PROFILES);
        assert!(ui.palette.is_none());
        press(&mut ui, KeyCode::Esc);
        assert!(ui.editor.as_ref().unwrap().browsing());
    }
    ui.key(key('/'));
    for c in "1082".chars() {
        ui.key(key(c));
    }
    press(&mut ui, KeyCode::Enter);
    assert!(ui.editor.as_ref().unwrap().browsing());
    assert_eq!(ui.editor.as_ref().unwrap().text(), draft);
}
#[test]
fn dropped_config_and_import_shortcut_replace_only_draft_then_use_normal_save() {
    let fixture = crate::import::tests::Fixture::new();
    let path = fixture.write(
        "中文 file.toml",
        "auto_start=true\nsocks5_listen='127.0.0.1:1234'\n",
    );
    for shortcut in [false, true] {
        let mut ui = import_ui();
        if shortcut {
            ui.key(event::KeyEvent::new(
                KeyCode::Char('o'),
                KeyModifiers::CONTROL,
            ));
            assert!(matches!(ui.prompt, Some(Prompt::Import)));
            ui.paste(&format!("\"{}\"", path.display()));
            press(&mut ui, KeyCode::Enter);
        } else {
            ui.paste(&format!("\"{}\"", path.display()));
        }
        assert!(ui.prompt.is_none());
        assert!(ui.editor.as_ref().unwrap().text().contains("1234"));
        assert_eq!(ui.editor.as_ref().unwrap().original, "auto_start=true\n");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "auto_start=true\nsocks5_listen='127.0.0.1:1234'\n"
        );
        assert!(
            matches!(ui.key(event::KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)), Input::Run(Action::Save {name, original, text}, None) if name == "proxy" && original == "auto_start=true\n" && text.contains("1234"))
        );
    }
}
#[test]
fn import_failure_cancel_and_confirmation_preserve_draft() {
    let fixture = crate::import::tests::Fixture::new();
    let path = fixture.write(
        "new.toml",
        "auto_start=true\nhttp_listen='127.0.0.1:9876'\n",
    );
    let mut ui = import_ui();
    ui.editor
        .as_mut()
        .unwrap()
        .import("auto_start=true\n# my draft\n".into())
        .unwrap();
    let old = ui.editor.as_ref().unwrap().text();
    ui.paste("missing-file.toml");
    assert!(ui.overlays.operation_failed);
    assert_eq!(ui.editor.as_ref().unwrap().text(), old);
    ui.key(event::KeyEvent::new(
        KeyCode::Char('o'),
        KeyModifiers::CONTROL,
    ));
    assert!(matches!(ui.prompt, Some(Prompt::Import)));
    press(&mut ui, KeyCode::Esc);
    ui.paste(path.to_str().unwrap());
    assert!(matches!(ui.prompt, Some(Prompt::ImportConfirm { .. })));
    ui.paste("ignored.toml");
    assert_eq!(ui.editor.as_ref().unwrap().text(), old);
    press(&mut ui, KeyCode::Esc);
    assert_eq!(ui.editor.as_ref().unwrap().text(), old);
    ui.paste(path.to_str().unwrap());
    assert!(matches!(ui.prompt, Some(Prompt::ImportConfirm { .. })));
    press(&mut ui, KeyCode::Char('y'));
    assert!(ui.prompt.is_none());
    assert!(ui.editor.as_ref().unwrap().text().contains("9876"));
    assert_eq!(ui.editor.as_ref().unwrap().original, "auto_start=true\n");
}
#[test]
fn pasting_inside_a_field_keeps_field_editing_and_ctrl_o_does_not_discard_input() {
    let mut ui = import_ui();
    // The first row is a boolean that toggles in place; open the next, text-like field.
    press(&mut ui, KeyCode::Down);
    press(&mut ui, KeyCode::Enter);
    assert!(!ui.editor.as_ref().unwrap().browsing());
    ui.key(event::KeyEvent::new(
        KeyCode::Char('o'),
        KeyModifiers::CONTROL,
    ));
    assert!(ui.prompt.is_none());
    ui.paste("true");
    assert!(ui.prompt.is_none());
    assert!(!ui.editor.as_ref().unwrap().browsing());
}
#[test]
fn yaml_import_review_renders_in_three_languages_and_small_windows() {
    use ratatui::backend::TestBackend;
    let fixture = crate::import::tests::Fixture::new();
    let path = fixture.write("source.yaml", "socks-port: 1088\nrules: ['MATCH,DIRECT']\n");
    let mut ui = import_ui();
    ui.paste(path.to_str().unwrap());
    assert!(matches!(ui.prompt, Some(Prompt::ImportConfirm { .. })));
    for lang in [
        crate::i18n::Language::English,
        crate::i18n::Language::Simplified,
        crate::i18n::Language::Traditional,
    ] {
        crate::i18n::with_language(lang, || {
            for (width, height) in [(110, 32), (60, 16), (20, 8)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|frame| ui.render(frame)).unwrap();
            }
        });
    }
    assert!(matches!(
        press(&mut ui, KeyCode::Char('y')),
        Input::Run(
            Action::ImportBundle {
                ref core_toml,
                ref routing_toml,
                ..
            },
            _,
        ) if core_toml.contains("1088") && routing_toml.is_some()
    ));
}
#[tokio::test]
#[ignore = "requires freshly built core binaries"]
async fn live_import_saves_each_core_without_changing_source_or_binding() {
    let fixture = crate::import::tests::Fixture::new();
    let home = fixture.0.join("manager");
    let socket = home.join("management.sock");
    let bin = crate::manager::test_binaries();
    let manager = tokio::spawn(crate::manager::serve(home, bin));
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let source = "socks-port: 11088\nrules: ['MATCH,DIRECT']\n";
    let path = fixture.write("导入 file.yaml", source);
    let mut ui = Ui::new(Kind::Core);
    for (name, kind) in [("proxy", Kind::Core)] {
        ui.kind = kind;
        ui.execute(
            &socket,
            Action::Create {
                name: name.into(),
                kind,
            },
            None,
        )
        .await;
        assert!(!ui.overlays.operation_failed);
        let original = ui.editor.as_ref().unwrap().original.clone();
        ui.execute(&socket, Action::List, None).await;
        let bound = ui
            .rows
            .iter()
            .find(|r| r.instance.name == name)
            .unwrap()
            .instance
            .config
            .clone();
        ui.paste(path.to_str().unwrap());
        assert!(matches!(ui.prompt, Some(Prompt::ImportConfirm { .. })));
        press(&mut ui, KeyCode::Char('y'));
        assert_eq!(std::fs::read_to_string(&bound).unwrap(), original);
        let Input::Run(action, _) = ui.key(event::KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::CONTROL,
        )) else {
            panic!("save");
        };
        ui.execute(&socket, action, None).await;
        assert!(!ui.overlays.operation_failed);
        let saved = std::fs::read_to_string(&bound).unwrap();
        assert_ne!(saved, original);
        ui.execute(&socket, Action::List, None).await;
        assert_eq!(
            ui.rows
                .iter()
                .find(|r| r.instance.name == name)
                .unwrap()
                .instance
                .config,
            bound
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    }
    crate::client::protocol::execute(&socket, crate::client::protocol::v2::Command::Shutdown)
        .await
        .unwrap();
    manager.await.unwrap().unwrap();
}
#[test]
fn profiles_page_shortcuts_and_activation_replace_context_menu() {
    let mut ui = sample_ui(true);
    assert!(!ui
        .operations()
        .iter()
        .any(|operation| matches!(operation, Operation::Start | Operation::Remove)));

    // Down/Up moves selection through unified [C]/[S] rows; Enter activates instead of opening a menu.
    press(&mut ui, KeyCode::Down);
    assert_eq!(ui.selected_profile, 1);
    press(&mut ui, KeyCode::Up);
    assert_eq!(ui.selected_profile, 0);
    assert!(matches!(press(&mut ui, KeyCode::Enter), Input::Idle));
    assert_eq!(ui.active_profile.as_deref(), Some("proxy"));
    assert_eq!(ui.kind, Kind::Core);

    // Direct instance shortcuts on Profiles.
    assert!(matches!(ui.key(key('e')), Input::Run(Action::Read(name), None) if name == "proxy"));
    assert!(matches!(ui.key(key('o')), Input::Idle));
    assert!(matches!(&ui.prompt, Some(Prompt::Config(name)) if name == "proxy"));
    press(&mut ui, KeyCode::Esc);
    assert!(ui.prompt.is_none());

    assert!(matches!(ui.key(key('d')), Input::Idle));
    assert!(ui.prompt.is_none());
    assert!(matches!(ui.key(key('r')), Input::Run(Action::Reload(name), None) if name == "proxy"));
    assert!(matches!(ui.key(key('R')), Input::Run(Action::Restart(name), None) if name == "proxy"));
    assert!(matches!(ui.key(key('c')), Input::Run(Action::Stop(name), None) if name == "proxy"));
    assert!(matches!(ui.key(key('n')), Input::Idle));
    assert!(matches!(ui.prompt, Some(Prompt::AddName(Kind::Core))));
    press(&mut ui, KeyCode::Esc);

    // Selecting Server row with Enter switches view kind to Server Overview.
    press(&mut ui, KeyCode::Down);
    assert!(matches!(press(&mut ui, KeyCode::Enter), Input::Idle));
    assert_eq!(ui.kind, Kind::Server);
    assert_eq!(ui.page, shell::OVERVIEW);

    let mut ui = sample_ui(false);
    assert!(ui
        .operations()
        .iter()
        .any(|operation| matches!(operation, Operation::UpdateSubscriptions)));
    assert!(!ui.operations().iter().any(|operation| matches!(
        operation,
        Operation::Stop | Operation::Restart | Operation::Reload
    )));
    assert!(matches!(ui.key(key('c')), Input::Run(Action::Start(name), None) if name == "proxy"));
    assert!(matches!(ui.key(key('R')), Input::Run(Action::Start(name), None) if name == "proxy"));
    assert!(matches!(ui.key(key('d')), Input::Idle));
    assert!(matches!(&ui.prompt, Some(Prompt::Remove(name)) if name == "proxy"));
}
#[test]
fn force_start_requires_confirmation_and_is_only_offered_for_stopped_cores() {
    let mut ui = sample_ui(false);
    ui.rows[0].state = "Unresponsive or unverified core".into();
    assert!(ui
        .operations()
        .iter()
        .any(|op| matches!(op, Operation::ForceStart)));
    assert!(matches!(ui.operation(Operation::ForceStart), Input::Idle));
    assert!(matches!(&ui.prompt, Some(Prompt::ForceStart(name)) if name == "proxy"));
    assert!(matches!(press(&mut ui, KeyCode::Enter), Input::Idle));
    assert!(ui.prompt.is_none());

    ui.operation(Operation::ForceStart);
    assert!(matches!(ui.key(key('n')), Input::Idle));
    assert!(ui.prompt.is_none());

    ui.operation(Operation::ForceStart);
    assert!(matches!(
        ui.key(key('y')),
        Input::Run(Action::ForceStart(name), Some(origin))
            if name == "proxy" && matches!(&origin.0, Prompt::ForceStart(_))
    ));
    assert!(ui.prompt.is_none());

    ui.operation(Operation::ForceStart);
    press(&mut ui, KeyCode::Esc);
    assert!(ui.prompt.is_none());

    let mut ui = sample_ui(true);
    assert!(!ui
        .operations()
        .iter()
        .any(|op| matches!(op, Operation::ForceStart)));
    assert!(matches!(ui.operation(Operation::ForceStart), Input::Idle));
    assert!(ui.prompt.is_none());
    ui.rows[0].pid = None;
    ui.rows[0].instance.kind = Kind::Server;
    ui.kind = Kind::Server;
    assert!(!ui
        .operations()
        .iter()
        .any(|op| matches!(op, Operation::ForceStart)));
    assert!(matches!(ui.operation(Operation::ForceStart), Input::Idle));
    assert!(ui.prompt.is_none());
}

#[test]
fn force_start_confirmation_explains_replacement_and_retained_processes() {
    crate::i18n::with_language(crate::i18n::Language::Simplified, || {
        let mut ui = sample_ui(false);
        ui.operation(Operation::ForceStart);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| ui.render(frame)).unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        let screen = screen.replace(' ', "");
        assert!(screen.contains("强制启动并覆盖旧会话"));
        assert!(screen.contains("proxy"));
        assert!(screen.contains("旧会话记录"));
        assert!(screen.contains("旧进程可能仍在运行"));
    });
}
#[test]
fn confirmations_require_y_and_cancel_safely_on_enter_n_or_esc() {
    let mut ui = sample_ui(false);
    ui.key(key('d'));
    assert!(matches!(&ui.prompt, Some(Prompt::Remove(name)) if name == "proxy"));
    press(&mut ui, KeyCode::Tab);
    press(&mut ui, KeyCode::Right);
    assert!(matches!(press(&mut ui, KeyCode::Enter), Input::Idle));
    assert!(ui.prompt.is_none());

    ui.key(key('d'));
    assert!(matches!(ui.key(key('n')), Input::Idle));
    assert!(ui.prompt.is_none());

    ui.key(key('d'));
    assert!(matches!(ui.key(key('y')), Input::Run(Action::Remove(name), _) if name == "proxy"));
    assert!(ui.prompt.is_none());

    ui.run_command(commands::Id::Shutdown);
    assert!(matches!(ui.prompt, Some(Prompt::Shutdown)));
    press(&mut ui, KeyCode::Esc);
    assert!(ui.prompt.is_none());

    ui.run_command(commands::Id::Shutdown);
    assert!(matches!(press(&mut ui, KeyCode::Enter), Input::Idle));
    assert!(ui.prompt.is_none());

    ui.run_command(commands::Id::Shutdown);
    assert!(matches!(ui.key(key('y')), Input::Run(Action::Shutdown, _)));
}
#[test]
fn configuration_paths_are_prefilled_and_paste_replaces_the_default() {
    let mut ui = sample_ui(false);
    ui.operation(Operation::Config);
    assert!(ui.input.ends_with("proxy.toml"));
    ui.paste_prompt("new path.toml");
    assert_eq!(ui.input, "new path.toml");
    press(&mut ui, KeyCode::Esc);
    ui.operation(Operation::Copy);
    assert!(ui.input.ends_with("proxy-copy.toml"));
    ui.key(event::KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    ));
    assert!(ui.input.is_empty());
}
#[test]
fn instance_overview_and_overlays_render_in_all_languages_and_small_windows() {
    use crate::i18n::{with_language, Language};
    use ratatui::backend::TestBackend;
    for language in [
        Language::English,
        Language::Simplified,
        Language::Traditional,
    ] {
        with_language(language, || {
            let mut ui = sample_ui(true);
            let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
            terminal.draw(|frame| ui.render(frame)).unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            let uptime_text = crate::client::format::duration(610);
            for value in [
                "proxy",
                "TUN",
                "127.0.0.1:1080",
                "12",
                "PID 42",
                uptime_text.as_str(),
                "ROUTE",
                "edge",
            ] {
                assert!(text.contains(value), "Missing {value}: {text}");
            }
            ui.navigate(shell::RULES);
            ui.key(key('t'));
            for (width, height) in [(100, 24), (20, 8), (8, 4)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|frame| ui.render(frame)).unwrap();
            }
            press(&mut ui, KeyCode::Esc);
            ui.navigate(PROFILES);
            press(&mut ui, KeyCode::Enter);
            terminal.draw(|frame| ui.render(frame)).unwrap();
        });
    }
}
#[test]
fn new_instance_name_creates_bound_config_without_a_second_path_prompt() {
    let mut ui = Ui::new(Kind::Core);
    ui.kind = Kind::Core;
    ui.prompt(Prompt::AddName(Kind::Core));
    ui.input = "core".into();
    let Input::Run(Action::Create { name, kind }, Some(origin)) =
        ui.key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("create action")
    };
    let (Prompt::AddName(prompt_kind), input) = *origin else {
        panic!("create origin")
    };
    assert_eq!(name, "core");
    assert_eq!(input, "core");
    assert_eq!(kind, Kind::Core);
    assert_eq!(prompt_kind, Kind::Core);
    assert!(ui.prompt.is_none());
}
#[test]
fn invalid_prompt_displays_error_inline_and_preserves_input() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = sample_ui(false);
        ui.prompt(Prompt::Config("proxy".into()));
        ui.input.clear();
        ui.input_cursor = 0;
        assert!(matches!(press(&mut ui, KeyCode::Enter), Input::Idle));
        assert!(matches!(&ui.prompt, Some(Prompt::Config(name)) if name == "proxy"));
        let error = ui.prompt_error.clone().expect("inline prompt error");

        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| ui.render(frame)).unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(
            screen.contains(&error),
            "missing inline prompt error in {screen}"
        );

        ui.key(key('x'));
        assert_eq!(ui.input, "x");
    });
}
#[tokio::test]
async fn save_conflicts_read_disk_once_and_keep_original_and_draft() {
    for (index, error) in [
        "File changed on disk; reopen before editing",
        "File changed during validation; reopen before editing",
    ]
    .into_iter()
    .enumerate()
    {
        let fixture = crate::import::tests::Fixture::new();
        let socket = fixture.0.join(format!("conflict-{index}.sock"));
        let listener = astra_platform::platform::LocalListener::bind(&socket).unwrap();
        let disk = "auto_start=true\n# external edit\n";
        let server = tokio::spawn(async move {
            use astra_ipc::management::v2::*;
            let (stream, request) =
                test_rpc::save_request(&listener, "auto_start=true\n", "auto_start=false\n").await;
            test_rpc::error(stream, request, error).await;
            let (stream, request) = test_rpc::next(&listener).await;
            assert!(
                matches!(&request.body, RequestBody::Query(Query::Document { instance }) if instance == "proxy")
            );
            test_rpc::reply(
                stream,
                request,
                ResponseBody::Document(Document {
                    instance: "proxy".into(),
                    path: "proxy.toml".into(),
                    text: disk.into(),
                    revision: "disk-revision".into(),
                    kind: astra_model::CoreKind::Core,
                }),
            )
            .await;
        });
        let original = "auto_start=true\n";
        let changed = "auto_start=false\n";
        let mut ui = Ui::new(Kind::Core);
        ui.editor = Some(Editor::new("proxy".into(), original.into()).with_kind(Kind::Core));
        ui.editor.as_mut().unwrap().import(changed.into()).unwrap();
        tokio::time::timeout(
            Duration::from_secs(3),
            ui.execute(
                &socket,
                Action::Save {
                    name: "proxy".into(),
                    original: original.into(),
                    text: changed.into(),
                },
                None,
            ),
        )
        .await
        .unwrap();
        server.await.unwrap();
        assert_eq!(ui.editor.as_ref().unwrap().text(), changed);
        assert_eq!(ui.editor.as_ref().unwrap().original, original);
        assert!(matches!(
            ui.prompt,
            Some(Prompt::OverwriteConflict {
                scope: crate::client::editor::EditorScope::Config,
                path: None,
            })
        ));
        let observed = ui.drafts.values().next().unwrap();
        assert!(observed.conflict);
        assert_eq!(observed.observed_disk.as_deref(), Some(disk));

        // Enter safely cancels conflict confirmation without overwriting or losing draft.
        assert!(matches!(press(&mut ui, KeyCode::Enter), Input::Idle));
        assert!(ui.prompt.is_none());
        assert_eq!(ui.editor.as_ref().unwrap().text(), changed);

        // 'o' overwrites disk with draft; 'l' reloads from disk.
        ui.prompt(Prompt::OverwriteConflict {
            scope: crate::client::editor::EditorScope::Config,
            path: None,
        });
        assert!(matches!(
            ui.key(key('o')),
            Input::Run(Action::Save { name, text, .. }, _) if name == "proxy" && text == changed
        ));
        ui.prompt(Prompt::OverwriteConflict {
            scope: crate::client::editor::EditorScope::Config,
            path: None,
        });
        assert!(matches!(
            ui.key(key('l')),
            Input::Run(Action::Read(name), _) if name == "proxy"
        ));
        astra_platform::platform::remove_socket(&socket);
    }
}
#[test]
fn form_save_error_preserves_draft_and_sets_banner_error_without_paused_recovery() {
    let mut ui = Ui::new(Kind::Core);
    let mut editor = Editor::new(
        "rules".into(),
        r#"socket = "/tmp/original.sock"
default_action = "direct"
"#
        .into(),
    );
    editor
        .key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    editor.paste("/tmp/new.sock");
    editor
        .key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let draft = editor.text();
    let selected = editor.form.selected;
    ui.editor = Some(editor);

    ui.notify_error("read only");
    assert!(ui.overlays.operation_failed);
    assert_eq!(ui.editor_error.as_deref(), Some("read only"));
    let editor = ui.editor.as_ref().unwrap();
    assert_eq!(editor.banner_error.as_deref(), Some("read only"));
    assert_eq!(editor.text(), draft);
    assert_eq!(editor.form.selected, selected);
    assert_eq!(ui.top_layer(), Some(layers::Layer::Editor));
}
#[test]
fn invalid_entry_stays_inside_field_and_displays_inline_error() {
    let mut ui = Ui::new(Kind::Core);
    let mut editor = Editor::new(
        "proxy".into(),
        include_str!("../../../../configs/native.toml").into(),
    );
    let doc = editor.document().unwrap();
    editor.focus_field(&doc, &[], "connect_timeout_secs");
    editor
        .key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    editor.paste("0");
    let original = editor.text();
    ui.editor = Some(editor);

    // Confirming an invalid value keeps Mode::Field open and populates inline error.
    press(&mut ui, KeyCode::Enter);
    assert!(matches!(
        &ui.editor.as_ref().unwrap().form.mode,
        crate::editor::Mode::Field { key, error: Some(_), .. } if key == "connect_timeout_secs"
    ));

    // Ctrl-S while invalid surfaces an error without mutating the underlying document.
    ui.key(event::KeyEvent::new(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
    ));
    assert!(ui.editor_error.is_some());
    assert_eq!(ui.editor.as_ref().unwrap().text(), original);

    // Esc cancels only the field and restores Mode::Browse with the original value.
    press(&mut ui, KeyCode::Esc);
    assert!(ui.editor.as_ref().unwrap().browsing());
    assert_eq!(ui.editor.as_ref().unwrap().text(), original);

    // Reopening the field and entering a valid number succeeds.
    press(&mut ui, KeyCode::Enter);
    ui.editor.as_mut().unwrap().paste("16");
    press(&mut ui, KeyCode::Enter);
    assert!(ui
        .editor
        .as_ref()
        .unwrap()
        .text()
        .contains("connect_timeout_secs = 16"));
}
#[test]
fn external_editor_roundtrip_keeps_original_and_recovers_invalid_or_conflicting_edits() {
    let home = std::env::temp_dir().join(format!("astra-external-ui-{}", std::process::id()));
    astra_platform::storage::private_dir(&home).unwrap();
    let mut ui = sample_ui(false);
    let original = "auto_start=true\nsocks5_listen='127.0.0.1:1080'\n";
    ui.editor = Some(Editor::new("proxy".into(), original.into()));
    assert!(matches!(
        ui.run_command(commands::Id::ExternalEditor),
        Input::ExternalEditor
    ));
    let (draft, _) = ui.prepare_external(&home).unwrap();
    let changed = original.replace("1080", "1088");
    std::fs::write(&draft.path, &changed).unwrap();
    ui.run_command(commands::Id::ReadExternal);
    assert_eq!(ui.editor.as_ref().unwrap().text(), changed);
    assert_eq!(ui.editor.as_ref().unwrap().original, original);
    assert!(
        matches!(ui.key(event::KeyEvent::new(KeyCode::Char('s'),KeyModifiers::CONTROL)),Input::Run(Action::Save{original:base,text,..},_) if base==original && text==changed)
    );
    // The external file may keep the old syntax across multiple edits.
    let legacy = format!("{changed}[subscription]\nurl='https://example.com/first'\n");
    std::fs::write(&draft.path, &legacy).unwrap();
    ui.read_external().unwrap();
    assert!(!ui
        .editor
        .as_ref()
        .unwrap()
        .text()
        .contains("[subscription]"));
    std::fs::write(&draft.path, legacy.replace("/first", "/second")).unwrap();
    ui.read_external().unwrap();
    assert!(ui.editor.as_ref().unwrap().text().contains("/second"));
    std::fs::write(&draft.path, &changed).unwrap();
    ui.read_external().unwrap();
    std::fs::write(&draft.path, "bad = [").unwrap();
    assert!(ui.read_external().is_err());
    assert_eq!(ui.editor.as_ref().unwrap().text(), changed);
    // Local edits made after the last external import cannot be silently replaced.
    ui.editor
        .as_mut()
        .unwrap()
        .import(changed.replace("1088", "1099"))
        .unwrap();
    std::fs::write(&draft.path, original).unwrap();
    assert!(ui.read_external().is_err());
    assert!(ui.editor.as_ref().unwrap().text().contains("1099"));
    assert!(ui.prepare_external(&home).is_err());
    assert_eq!(ui.external_draft.as_ref().unwrap().path, draft.path);

    std::fs::remove_file(draft.path).unwrap();
    std::fs::remove_dir(home.join("external-drafts")).unwrap();
    std::fs::remove_dir(home).unwrap();
}
#[test]
fn bad_local_input_keeps_prompt_open_with_inline_error() {
    let mut ui = Ui::new(Kind::Core);
    ui.prompt(Prompt::Config("proxy".into()));
    press(&mut ui, KeyCode::Enter);
    assert!(matches!(&ui.prompt, Some(Prompt::Config(name)) if name == "proxy"));
    assert!(ui.prompt_error.is_some());
}
#[test]
fn layer_stack_precedence_consumes_closes_and_passes_globals() {
    let mut ui = sample_ui(false);
    let mut editor = Editor::new(
        "proxy".into(),
        "[[outbounds]]\ntag='n1'\nkind='vless'\nserver='1.1.1.1:443'\nuuid='secret'\n".into(),
    )
    .with_kind(Kind::Core);
    let doc = editor.document().unwrap();
    let path = vec![
        astra_model::document::PathPart::Key("outbounds".into()),
        astra_model::document::PathPart::Index(0),
    ];
    editor.form.path = path.clone();
    editor.focus_field(&doc, &path, "uuid");
    ui.editor = Some(editor);
    assert_eq!(ui.top_layer(), Some(layers::Layer::Editor));

    // Mode::Field owns digits, q, ?, and F2 before global/page shortcuts.
    press(&mut ui, KeyCode::Enter);
    assert!(matches!(ui.key(key('1')), Input::Idle));
    assert_eq!(ui.page, PROFILES);
    assert!(matches!(ui.key(key('q')), Input::Idle));
    assert!(matches!(ui.key(key('?')), Input::Idle));
    assert!(ui.help_scroll.is_none());
    press(&mut ui, KeyCode::F(2));
    assert!(ui.palette.is_none());
    press(&mut ui, KeyCode::Esc);
    assert!(ui.editor.as_ref().unwrap().browsing());

    // Open Palette above Editor, confirm Esc restores Editor, then test Help above Palette.
    ui.key(event::KeyEvent::new(
        KeyCode::Char('k'),
        KeyModifiers::CONTROL,
    ));
    assert_eq!(ui.top_layer(), Some(layers::Layer::Palette));
    assert!(matches!(ui.key(key('q')), Input::Idle));

    // Help replaces Palette when opened via F1 while keeping Editor underneath.
    press(&mut ui, KeyCode::F(1));
    assert_eq!(ui.top_layer(), Some(layers::Layer::Help));
    assert!(ui.palette.is_none());

    // When both Help and Palette are active, Esc unwinds strictly top-down: Help -> Palette -> Editor -> None.
    ui.palette = Some(shell::Palette::default());
    assert_eq!(ui.top_layer(), Some(layers::Layer::Help));

    press(&mut ui, KeyCode::Esc);
    assert!(ui.help_scroll.is_none());
    assert_eq!(ui.top_layer(), Some(layers::Layer::Palette));

    press(&mut ui, KeyCode::Esc);
    assert!(ui.palette.is_none());
    assert_eq!(ui.top_layer(), Some(layers::Layer::Editor));

    press(&mut ui, KeyCode::Esc);
    assert!(ui.editor.is_none());
    assert_eq!(ui.top_layer(), None);
}
#[test]
fn quit_unsaved_saves_discards_cancels_and_handles_double_ctrl_c() {
    let mut ui = sample_ui(false);
    let mut editor = Editor::new("proxy".into(), "auto_start=true\n".into()).with_kind(Kind::Core);
    editor.import("auto_start=false\n".into()).unwrap();
    ui.editor = Some(editor);
    assert!(ui.has_unsaved_drafts());

    // Pressing q with unsaved drafts opens QuitUnsaved confirmation instead of quitting.
    assert!(matches!(ui.key(key('q')), Input::Idle));
    assert!(matches!(ui.prompt, Some(Prompt::QuitUnsaved)));
    assert_eq!(ui.top_layer(), Some(layers::Layer::Confirm));

    // Enter safely cancels.
    assert!(matches!(press(&mut ui, KeyCode::Enter), Input::Idle));
    assert!(ui.prompt.is_none());
    assert!(!ui.quit_after_save);

    // y saves dirty draft(s) and arms quit_after_save.
    ui.key(key('q'));
    assert!(matches!(
        ui.key(key('y')),
        Input::Run(Action::Save { name, text, .. }, None)
            if name == "proxy" && text == "auto_start=false\n"
    ));
    assert!(ui.quit_after_save);
    assert!(ui.prompt.is_none());

    // d discards and quits immediately.
    ui.quit_after_save = false;
    ui.key(key('q'));
    assert!(matches!(ui.key(key('d')), Input::Quit));
    assert!(ui.quit_confirmed);
    assert!(ui.prompt.is_none());

    // Double Ctrl-C: first opens QuitUnsaved, second quits unconditionally.
    ui.quit_confirmed = false;
    let ctrl_c = event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(matches!(ui.key(ctrl_c), Input::Idle));
    assert!(matches!(ui.prompt, Some(Prompt::QuitUnsaved)));
    assert!(matches!(ui.key(ctrl_c), Input::Quit));
    assert!(ui.quit_confirmed);
}
#[tokio::test]
async fn start_outcome_handles_started_config_regenerated_and_stale_session() {
    let fixture = crate::import::tests::Fixture::new();
    let socket = fixture.0.join("start-outcome.sock");
    let listener = astra_platform::platform::LocalListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        use astra_ipc::management::v2::*;
        let (stream, request) = test_rpc::next(&listener).await;
        test_rpc::reply(
            stream,
            request,
            ResponseBody::StartOutcome(StartOutcome::Started {
                message: "Started".into(),
            }),
        )
        .await;

        let (stream, request) = test_rpc::next(&listener).await;
        test_rpc::reply(
            stream,
            request,
            ResponseBody::StartOutcome(StartOutcome::ConfigRegenerated(Document {
                instance: "proxy".into(),
                path: "/configs/proxy.toml".into(),
                text: "auto_start=true\n".into(),
                revision: "rev-1".into(),
                kind: astra_model::CoreKind::Core,
            })),
        )
        .await;

        let (stream, request) = test_rpc::next(&listener).await;
        test_rpc::reply(
            stream,
            request,
            ResponseBody::StartOutcome(StartOutcome::StaleSession {
                message: "Stale session".into(),
            }),
        )
        .await;
    });

    let mut ui = sample_ui(false);
    ui.execute(&socket, Action::Start("proxy".into()), None)
        .await;
    assert!(!ui.overlays.operation_failed);
    assert!(ui.prompt.is_none());

    ui.execute(&socket, Action::Start("proxy".into()), None)
        .await;
    assert!(!ui.overlays.operation_failed);
    assert!(ui.editor.is_some());
    assert_eq!(ui.editor.as_ref().unwrap().text(), "auto_start=true\n");
    ui.editor = None;

    ui.execute(&socket, Action::Start("proxy".into()), None)
        .await;
    assert!(matches!(&ui.prompt, Some(Prompt::ForceStart(name)) if name == "proxy"));
    assert!(matches!(
        ui.key(key('y')),
        Input::Run(Action::ForceStart(name), _) if name == "proxy"
    ));

    server.await.unwrap();
    astra_platform::platform::remove_socket(&socket);
}
#[test]
fn editor_single_esc_suspends_and_c_saves_dirty_draft_before_starting() {
    let mut ui = sample_ui(false);
    let mut editor = Editor::new(
        "proxy".into(),
        "auto_start = true\nsocks5_listen = \"127.0.0.1:1080\"\n[tun]\nenabled = false\n".into(),
    )
    .with_kind(Kind::Core);
    editor.form.path = vec![astra_model::document::PathPart::Key("tun".into())];
    ui.editor = Some(editor);

    // Pressing Esc once from nested Browse mode suspends the editor without collapsing sections first.
    assert!(matches!(press(&mut ui, KeyCode::Esc), Input::Idle));
    assert!(ui.editor.is_none());

    // Pressing c on a dirty draft emits Action::Save and queues Start via take_pending_action().
    let mut editor = Editor::new("proxy".into(), "auto_start=true\n".into()).with_kind(Kind::Core);
    editor.import("auto_start=false\n".into()).unwrap();
    ui.editor = Some(editor);
    let Input::Run(save, None) = ui.key(key('c')) else {
        panic!("expected save before start")
    };
    assert!(
        matches!(&save, Action::Save { name, text, .. } if name == "proxy" && text == "auto_start=false\n")
    );
    assert_eq!(ui.pending_connect.as_deref(), Some("proxy"));

    ui.apply_operation(
        crate::client::operations::JobResult::Done {
            message: "Saved".into(),
            rows: None,
            quit: false,
        },
        &save,
        crate::client::operations::ApplyContext {
            same: true,
            log_target_current: true,
            background: false,
        },
    );
    assert!(matches!(
        ui.take_pending_action(),
        Some(Action::Start(name)) if name == "proxy"
    ));

    // Once clean, c emits Start (when stopped) or Stop (when running) directly.
    assert!(matches!(
        ui.key(key('c')),
        Input::Run(Action::Start(name), None) if name == "proxy"
    ));
}
#[tokio::test]
#[ignore = "run after cargo build --workspace"]
async fn live_recovery_and_defaults() {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let directory = std::env::temp_dir().join(format!("astra-ui-recover-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let home = directory.join("state");
    let socket = home.join("management.sock");
    let bin = crate::manager::test_binaries();
    let manager = tokio::spawn(crate::manager::serve(home.clone(), bin));
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut ui = Ui::new(Kind::Core);
    ui.client.state_dir = home.clone();
    ui.kind = Kind::Core;
    ui.execute(
        &socket,
        Action::Create {
            name: "core".into(),
            kind: Kind::Core,
        },
        Some((Prompt::AddName(Kind::Core), "core".into())),
    )
    .await;
    let path = ui.rows[0].instance.config.clone();
    assert!(path.is_file());
    assert!(!ui.overlays.operation_failed);
    assert_eq!(
        ui.editor.as_ref().unwrap().text(),
        std::fs::read_to_string(&path).unwrap()
    );
    // An invalid listen address is rejected by the core; form state & banner error survive without pausing UI.
    let editor = ui.editor.as_mut().unwrap();
    let doc = editor.document().unwrap();
    editor.focus_field(&doc, &[], "socks5_listen");
    editor
        .key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    editor.paste("invalid-addr");
    editor
        .key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let draft_text = ui.editor.as_ref().unwrap().text();
    let Input::Run(save, _) = ui.key(event::KeyEvent::new(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
    )) else {
        panic!("save action");
    };
    ui.execute(&socket, save, None).await;
    assert!(ui.editor_error.is_some());
    assert!(ui.editor.as_ref().unwrap().banner_error.is_some());
    assert_eq!(ui.editor.as_ref().unwrap().text(), draft_text);
    assert!(!std::fs::read_to_string(&path)
        .unwrap()
        .contains("invalid-addr"));
    ui.editor = None;
    // A removed config during start is recreated and opened, never started silently.
    std::fs::remove_file(&path).unwrap();
    ui.execute(&socket, Action::Start("core".into()), None)
        .await;
    assert!(ui.editor.is_some());
    assert!(!ui.overlays.operation_failed);
    assert!(crate::client::protocol::instances(&socket)
        .await
        .unwrap()
        .rows[0]
        .pid
        .is_none());
    // Path occupied by a directory surfaces operation failure cleanly.
    let blocked = directory.join("occupied.toml");
    std::fs::create_dir(&blocked).unwrap();
    ui.editor = None;
    ui.execute(
        &socket,
        Action::SetConfig("core".into(), blocked.clone()),
        Some((Prompt::Config("core".into()), blocked.display().to_string())),
    )
    .await;
    assert!(ui.overlays.operation_failed);
    // Repair a real filesystem error and run SetConfig without restarting the UI.
    let locked = directory.join("locked");
    #[cfg(unix)]
    {
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    }
    #[cfg(windows)]
    std::fs::write(&locked, "parent occupied by file").unwrap();
    let locked_path = locked.join("core.toml");
    ui.execute(
        &socket,
        Action::SetConfig("core".into(), locked_path.clone()),
        Some((
            Prompt::Config("core".into()),
            locked_path.display().to_string(),
        )),
    )
    .await;
    assert!(ui.overlays.operation_failed);
    #[cfg(unix)]
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    #[cfg(windows)]
    {
        std::fs::remove_file(&locked).unwrap();
        std::fs::create_dir(&locked).unwrap();
    }
    ui.execute(
        &socket,
        Action::SetConfig("core".into(), locked_path.clone()),
        Some((
            Prompt::Config("core".into()),
            locked_path.display().to_string(),
        )),
    )
    .await;
    assert!(!ui.overlays.operation_failed);
    assert!(ui.editor.is_some());
    assert!(locked_path.is_file());
    crate::client::protocol::execute(&socket, crate::client::protocol::v2::Command::Shutdown)
        .await
        .unwrap();
    manager.await.unwrap().unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn rules_page_renders_rule_editor_edits_reorders_searches_tests_and_saves_routing_only() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = sample_ui(true);
        ui.details.get_mut("proxy").unwrap().explanation_supported = true;
        let Input::Run(Action::ReadRouting(name), None) = ui.navigate(shell::RULES) else {
            panic!("switching to Rules should emit ReadRouting");
        };
        assert_eq!(name, "proxy");
        assert!(ui.editor.is_none());

        // Loading state before ReadRouting finishes renders cleanly.
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| ui.render(f)).unwrap();
        let loading_screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(loading_screen.contains("Loading routing rules"));

        let initial = "default_action='direct'\n[[rules]]\nkind='domain_suffix'\nvalue='first.test'\naction='direct'\n[[rules]]\nkind='domain_exact'\nvalue='second.test'\naction='block'\n[rule_sets.ads]\nbehavior='domain'\npayload=['+.ads.test']\n";
        let prepared = crate::client::operations::OperationInput::capture(&ui)
            .prepare_routing("proxy".into(), initial.into());
        ui.apply_operation(
            crate::client::operations::JobResult::RoutingDocument { prepared },
            &Action::ReadRouting("proxy".into()),
            crate::client::operations::ApplyContext {
                same: true,
                log_target_current: true,
                background: false,
            },
        );
        assert!(ui.editing_routing());

        // Standalone and changed banners appear above the rule editor when applicable.
        ui.rows
            .iter_mut()
            .find(|r| r.instance.name == "proxy")
            .unwrap()
            .changed = true;
        terminal.draw(|f| ui.render(f)).unwrap();
        let changed_screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(changed_screen.contains("Rules · proxy"), "{changed_screen}");
        assert!(
            changed_screen.contains("Changed on disk"),
            "{changed_screen}"
        );
        assert!(changed_screen.contains("n add rule"), "{changed_screen}");

        // Interactive add rule (`n`), edit field (`Enter`), reorder (`K`/`J`), delete (`d`), toggle rule_set (`e`), search (`/`).
        let editor = ui.rule_editor.as_mut().unwrap();
        let doc = editor.document().unwrap();
        editor.focus_field(&doc, &[], "default_action");
        press(&mut ui, KeyCode::Char('n'));
        press(&mut ui, KeyCode::Enter);
        ui.rule_editor.as_mut().unwrap().paste("added.test");
        press(&mut ui, KeyCode::Enter);
        ui.rule_editor.as_mut().unwrap().paste("block");
        press(&mut ui, KeyCode::Enter);
        assert!(ui
            .rule_editor
            .as_ref()
            .unwrap()
            .text()
            .contains("added.test"));

        // Move newly added 3rd rule up with `K` and back down with `J`.
        let doc = ui.rule_editor.as_ref().unwrap().document().unwrap();
        ui.rule_editor
            .as_mut()
            .unwrap()
            .focus_item(&doc, "rules", 2);
        ui.key(event::KeyEvent::new(
            KeyCode::Char('K'),
            KeyModifiers::SHIFT,
        ));
        let doc = ui.rule_editor.as_ref().unwrap().document().unwrap();
        assert_eq!(doc["rules"][1]["value"].as_str(), Some("added.test"));
        ui.key(event::KeyEvent::new(
            KeyCode::Char('J'),
            KeyModifiers::SHIFT,
        ));
        let doc = ui.rule_editor.as_ref().unwrap().document().unwrap();
        assert_eq!(doc["rules"][2]["value"].as_str(), Some("added.test"));
        for (key, index) in [(KeyCode::Home, 0), (KeyCode::End, 2)] {
            ui.key(event::KeyEvent::new(key, KeyModifiers::CONTROL));
            let doc = ui.rule_editor.as_ref().unwrap().document().unwrap();
            assert_eq!(doc["rules"][index]["value"].as_str(), Some("added.test"));
        }

        // Delete added rule with `d`, then toggle rule_set `ads` with `e`.
        press(&mut ui, KeyCode::Char('d'));
        assert!(!ui
            .rule_editor
            .as_ref()
            .unwrap()
            .text()
            .contains("added.test"));
        let doc = ui.rule_editor.as_ref().unwrap().document().unwrap();
        ui.rule_editor.as_mut().unwrap().focus_field(
            &doc,
            &[
                astra_model::document::PathPart::Key("rule_sets".into()),
                astra_model::document::PathPart::Key("ads".into()),
            ],
            "behavior",
        );
        ui.key(key('e'));
        assert_eq!(
            ui.rule_editor.as_ref().unwrap().document().unwrap()["rule_sets"]["ads"]["enabled"]
                .as_bool(),
            Some(false)
        );
        assert_eq!(ui.page, shell::RULES);

        // Search with `/` inside Rules page, then explain route with `t` and `Ctrl-T`.
        ui.key(key('/'));
        assert!(!ui.rule_editor.as_ref().unwrap().browsing());
        for c in "second.test".chars() {
            ui.key(key(c));
        }
        press(&mut ui, KeyCode::Enter);
        assert!(ui.rule_editor.as_ref().unwrap().browsing());

        ui.key(key('t'));
        assert!(matches!(ui.prompt, Some(Prompt::Explain(ref name)) if name == "proxy"));
        press(&mut ui, KeyCode::Esc);
        assert!(ui.prompt.is_none());

        ui.key(event::KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::CONTROL,
        ));
        assert!(matches!(ui.prompt, Some(Prompt::Explain(ref name)) if name == "proxy"));
        press(&mut ui, KeyCode::Esc);

        // Ctrl-S saves ONLY routing via Action::SaveRouting (never Action::Save).
        let Input::Run(save, None) = ui.key(event::KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::CONTROL,
        )) else {
            panic!("expected SaveRouting");
        };
        assert!(matches!(save, Action::SaveRouting { ref name, .. } if name == "proxy"));
        assert!(ui.drafts.is_empty());
    });
}

#[test]
fn vim_chords_palette_and_editor_fold_never_conflict_with_connect_or_inputs() {
    let mut ui = sample_ui(false);
    let ctrl = |c| event::KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);

    // `:` opens the Command Palette from Profiles and Overview.
    assert!(matches!(ui.key(key(':')), Input::Idle));
    assert!(ui.palette.is_some());
    press(&mut ui, KeyCode::Esc);
    assert!(ui.palette.is_none());

    ui.page = shell::OVERVIEW;
    assert!(matches!(ui.key(key(':')), Input::Idle));
    assert!(ui.palette.is_some());
    press(&mut ui, KeyCode::Esc);

    // Help overlay supports j / k and Ctrl-D / Ctrl-U without mutating background pages.
    press(&mut ui, KeyCode::F(1));
    assert_eq!(ui.help_scroll, Some(0));
    ui.key(key('j'));
    assert_eq!(ui.help_scroll, Some(1));
    ui.key(key('k'));
    assert_eq!(ui.help_scroll, Some(0));
    ui.key(ctrl('d'));
    assert!(ui.help_scroll.unwrap_or(0) > 0);
    ui.key(ctrl('u'));
    assert_eq!(ui.help_scroll, Some(0));
    press(&mut ui, KeyCode::Esc);
    assert!(ui.help_scroll.is_none());

    // `:` opens the Command Palette from LogViewer browse.
    ui.viewer = Some(crate::client::logs::Viewer::new(
        "proxy".into(),
        Default::default(),
    ));
    assert!(matches!(ui.key(key(':')), Input::Idle));
    assert!(ui.palette.is_some());
    press(&mut ui, KeyCode::Esc);
    assert!(ui.palette.is_none());
    ui.viewer = None;

    // Input prompts capture `:` rather than opening the palette.
    ui.prompt(Prompt::Explain("proxy".into()));
    assert!(matches!(ui.key(key(':')), Input::Idle));
    assert!(ui.palette.is_none());
    press(&mut ui, KeyCode::Esc);
    assert!(ui.prompt.is_none());

    // In Editor browse: `zc` folds cleanly without connecting, standalone `c` starts the instance,
    // `:` opens the Command Palette, and Mode::Field captures `:`.
    ui.editor = Some(
        Editor::new(
            "proxy".into(),
            "auto_start = false\nsocks5_listen = \"127.0.0.1:1080\"\n\n[[outbounds]]\ntag = \"edge\"\nkind = \"socks5\"\nserver = \"127.0.0.1:1080\"\n".into(),
        )
        .with_kind(Kind::Core),
    );
    ui.key(key('z'));
    assert!(ui.editor.as_ref().unwrap().form.vim_z);
    assert!(matches!(ui.key(key('c')), Input::Idle));
    assert!(!ui.editor.as_ref().unwrap().form.vim_z);
    assert!(matches!(
        ui.key(key('c')),
        Input::Run(Action::Start(ref name), None) if name == "proxy"
    ));

    assert!(matches!(ui.key(key(':')), Input::Idle));
    assert!(ui.palette.is_some());
    press(&mut ui, KeyCode::Esc);
    assert!(ui.palette.is_none());

    ui.key(key('j'));
    press(&mut ui, KeyCode::Enter);
    assert!(!ui.editor.as_ref().unwrap().browsing());
    assert!(matches!(ui.key(key(':')), Input::Idle));
    assert!(ui.palette.is_none());
    press(&mut ui, KeyCode::Esc);
    assert!(ui.editor.as_ref().unwrap().browsing());

    // OverwriteConflict preserves single-key `l` reload.
    ui.prompt(Prompt::OverwriteConflict {
        scope: crate::client::editor::EditorScope::Config,
        path: None,
    });
    assert!(matches!(
        ui.key(key('l')),
        Input::Run(Action::Read(ref name), _) if name == "proxy"
    ));
}

#[test]
fn no_color_env_only_disables_color_when_non_empty() {
    use std::ffi::OsStr;
    assert!(no_color_disabled(None));
    assert!(no_color_disabled(Some(OsStr::new(""))));
    assert!(!no_color_disabled(Some(OsStr::new("1"))));
    assert!(!no_color_disabled(Some(OsStr::new("0"))));
}

#[test]
fn profiles_monochrome_and_ansi16_preserve_selection_and_tab_visibility() {
    use crate::i18n::{with_language, Language};
    use ratatui::{backend::TestBackend, style::Modifier};

    for language in [Language::English, Language::Simplified] {
        with_language(language, || {
            for (width, height) in [(70, 24), (80, 24), (120, 36), (140, 40), (20, 6)] {
                let ui = sample_ui(true);
                ui.set_palette(crate::theme::BLUE, settings::ColorDepth::Monochrome);
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|frame| {
                        ui.render(frame);
                        ui.apply_palette(frame);
                    })
                    .unwrap();
                let buf = terminal.backend().buffer();
                for cell in &buf.content {
                    assert_eq!(
                        cell.fg,
                        Color::Reset,
                        "monochrome fg must be Reset at {width}x{height}"
                    );
                    assert_eq!(
                        cell.bg,
                        Color::Reset,
                        "monochrome bg must be Reset at {width}x{height}"
                    );
                }
                if width >= 70 && height >= 24 {
                    let hits = ui.hits.borrow();
                    let row_rect = hits
                        .iter()
                        .find_map(|(rect, target)| {
                            matches!(target, dashboard::Target::Row(0)).then_some(*rect)
                        })
                        .expect("selected profile row hit rect");
                    for y in row_rect.top()..row_rect.bottom() {
                        let mut x = row_rect.left();
                        while x < row_rect.right() {
                            let cell = &buf[(x, y)];
                            assert!(
                                cell.modifier.contains(Modifier::REVERSED),
                                "selected row cell ({x},{y}) missing REVERSED at {width}x{height} lang={language:?}"
                            );
                            x += crate::kit::text::width(cell.symbol()).max(1) as u16;
                        }
                    }
                    let tab_rect = hits
                        .iter()
                        .find_map(|(rect, target)| {
                            matches!(target, dashboard::Target::Page(p) if *p == PROFILES)
                                .then_some(*rect)
                        })
                        .expect("active page tab hit rect");
                    let mut x = tab_rect.left();
                    while x < tab_rect.right() {
                        let cell = &buf[(x, tab_rect.y)];
                        let m = cell.modifier;
                        assert!(
                            m.contains(Modifier::REVERSED | Modifier::BOLD),
                            "active tab cell ({x},{}) missing REVERSED|BOLD at {width}x{height} lang={language:?}: {m:?}",
                            tab_rect.y
                        );
                        x += crate::kit::text::width(cell.symbol()).max(1) as u16;
                    }
                }
            }

            // Same Profiles scene in Ansi16: selected row remains distinguishable and no Rgb/Indexed remain.
            for (width, height) in [(80, 24), (120, 36)] {
                let ui = sample_ui(true);
                ui.set_palette(crate::theme::BLUE, settings::ColorDepth::Ansi16);
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|frame| {
                        ui.render(frame);
                        ui.apply_palette(frame);
                    })
                    .unwrap();
                let buf = terminal.backend().buffer();
                for cell in &buf.content {
                    assert!(
                        !matches!(cell.fg, Color::Rgb(..) | Color::Indexed(_)),
                        "ansi16 fg leaked {:?}",
                        cell.fg
                    );
                    assert!(
                        !matches!(cell.bg, Color::Rgb(..) | Color::Indexed(_)),
                        "ansi16 bg leaked {:?}",
                        cell.bg
                    );
                }
                let row_rect = ui
                    .hits
                    .borrow()
                    .iter()
                    .find_map(|(rect, target)| {
                        matches!(target, dashboard::Target::Row(0)).then_some(*rect)
                    })
                    .expect("selected profile row hit rect");
                for y in row_rect.top()..row_rect.bottom() {
                    let mut x = row_rect.left();
                    while x < row_rect.right() {
                        let cell = &buf[(x, y)];
                        assert!(
                            cell.bg != Color::Reset || cell.modifier.contains(Modifier::REVERSED),
                            "ansi16 selected row cell ({x},{y}) not distinguishable"
                        );
                        x += crate::kit::text::width(cell.symbol()).max(1) as u16;
                    }
                }
            }

            // Ansi256 leaves no Color::Rgb cells; custom accent remaps only BLUE.
            let ui = sample_ui(true);
            ui.set_palette(crate::theme::BLUE, settings::ColorDepth::Ansi256);
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            terminal
                .draw(|frame| {
                    ui.render(frame);
                    ui.apply_palette(frame);
                })
                .unwrap();
            for cell in &terminal.backend().buffer().content {
                assert!(!matches!(cell.fg, Color::Rgb(..)));
                assert!(!matches!(cell.bg, Color::Rgb(..)));
            }

            let teal = Color::Rgb(15, 118, 110);
            ui.set_palette(teal, settings::ColorDepth::TrueColor);
            terminal
                .draw(|frame| {
                    ui.render(frame);
                    ui.apply_palette(frame);
                })
                .unwrap();
            let buf = terminal.backend().buffer();
            let tab_rect = ui
                .hits
                .borrow()
                .iter()
                .find_map(|(rect, target)| {
                    matches!(target, dashboard::Target::Page(p) if *p == PROFILES).then_some(*rect)
                })
                .expect("active page tab hit rect");
            assert_eq!(buf[(tab_rect.x, tab_rect.y)].bg, teal);
        });
    }
}

#[test]
fn prompt_strip_selection_status_and_page_help_use_track_a_styling() {
    use crate::i18n::{with_language, Language};
    use ratatui::{backend::TestBackend, style::Modifier};

    with_language(Language::English, || {
        // Selection status preserves "State: Running" with Green Running and uses client::format::duration.
        let mut ui = sample_ui(true);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| ui.render(frame)).unwrap();
        let buf = terminal.backend().buffer();
        let screen: String = buf.content.iter().map(|c| c.symbol()).collect();
        assert!(screen.contains("State: Running"));
        assert!(screen.contains(&crate::client::format::duration(610)));
        let running_cell = (0..24)
            .find_map(|y| {
                let row: String = (0..80).map(|x| buf[(x, y)].symbol()).collect();
                row.find("State: Running")
                    .map(|idx| &buf[(idx as u16 + 7, y)])
            })
            .expect("State: Running row");
        assert_eq!(running_cell.fg, Color::Green);

        // Prompt strip: BOLD+Yellow title, FOCUS › prefix, Red ✗ error.
        ui.prompt(Prompt::Config("proxy".into()));
        ui.input = "foo.toml".into();
        ui.input_cursor = 3;
        ui.prompt_error = Some("invalid path".into());
        terminal.draw(|frame| ui.render(frame)).unwrap();
        let buf = terminal.backend().buffer();
        let prompt_y = (0..24)
            .find(|&y| {
                let row: String = (0..80).map(|x| buf[(x, y)].symbol()).collect();
                row.contains("› foo▏.toml")
            })
            .expect("prompt input line with ›");
        assert_eq!(buf[(0, prompt_y)].symbol(), "›");
        assert_eq!(buf[(0, prompt_y)].fg, crate::kit::theme::FOCUS);
        assert_eq!(buf[(0, prompt_y - 1)].fg, Color::Yellow);
        assert!(buf[(0, prompt_y - 1)].modifier.contains(Modifier::BOLD));
        let err_row: String = (0..80).map(|x| buf[(x, prompt_y + 1)].symbol()).collect();
        assert!(err_row.starts_with("✗ invalid path"), "err_row={err_row}");
        assert_eq!(buf[(0, prompt_y + 1)].fg, Color::Red);

        // Page help popup renders with rounded focused Panel.
        ui.prompt = None;
        ui.prompt_error = None;
        press(&mut ui, KeyCode::F(1));
        terminal.draw(|frame| ui.render(frame)).unwrap();
        let buf = terminal.backend().buffer();
        let corner = (0..24)
            .find_map(|y| {
                (0..80)
                    .find(|&x| buf[(x, y)].symbol() == "╭" && buf[(x + 2, y)].symbol() == "P")
                    .map(|x| (x, y))
            })
            .expect("rounded page help popup border");
        assert_eq!(buf[corner].fg, crate::kit::theme::FOCUS);
        let title_row: String = (0..80).map(|x| buf[(x, corner.1)].symbol()).collect();
        assert!(title_row.contains(" Page operations "));
    });
}

#[test]
fn nodes_page_disambiguates_i18n_switches_sources_tracks_dirty_dots_and_syncs_tag_union() {
    use crate::client::protocol::{NodeSourceInfo, NodeSourceKind};
    use ratatui::backend::TestBackend;

    // i18n keeps Nodes config distinct from Node tests in Chinese & English.
    crate::i18n::with_language(crate::i18n::Language::Simplified, || {
        assert_eq!(t("Nodes"), "节点配置");
        assert_eq!(t("Node tests"), "节点测试");
    });

    let mut ui = Ui::new(Kind::Core);
    ui.rows.push(Row {
        instance: Instance {
            name: "proxy".into(),
            kind: Kind::Core,
            config: "/tmp/proxy.toml".into(),
        },
        pid: None,
        state: "Stopped".into(),
        uptime: 0,
        changed: false,
    });
    ui.active_profile = Some("proxy".into());
    ui.page = shell::NODES;

    let companion = PathBuf::from("/tmp/proxy.nodes.toml");
    let external = PathBuf::from("/tmp/nodes/hk.nodes.toml");
    ui.node_sources_instance = Some("proxy".into());
    ui.node_sources = vec![
        NodeSourceInfo {
            path: companion.clone(),
            relative_or_name: "proxy.nodes.toml".into(),
            kind: NodeSourceKind::Companion,
            exists: false,
            writable: true,
            outbound_count: 0,
            subscription_url: None,
        },
        NodeSourceInfo {
            path: external.clone(),
            relative_or_name: "nodes/hk.nodes.toml".into(),
            kind: NodeSourceKind::External,
            exists: true,
            writable: true,
            outbound_count: 1,
            subscription_url: None,
        },
    ];
    ui.active_node_source = Some(companion.clone());
    ui.cached_node_tags.insert("proxy".into(), vec!["hk-ext".into()]);
    let mut node_ed = Editor::new_nodes(
        "proxy".into(),
        crate::app::Document::nodes_template().to_owned(),
    )
    .with_source_path(Some(companion.clone()))
    .with_new_file(true);
    // Dirty the companion editor and check SaveNodes carries original: None.
    node_ed
        .import("[[outbounds]]\ntag='cmp-1'\nkind='socks5'\nserver='127.0.0.1:1080'\n".into())
        .unwrap();
    ui.node_editor = Some(node_ed);
    ui.rule_editor = Some(Editor::new_routing("proxy".into(), "default_action='direct'\n".into()));
    ui.sync_editor_tags();

    // Routing action choices receive the merged union (unsaved cmp-1 + external hk-ext).
    let rdoc = ui.rule_editor.as_ref().unwrap().document().unwrap();
    let action_choices = ui
        .rule_editor
        .as_ref()
        .unwrap()
        .field_choices(&rdoc, "default_action", &crate::kit::TextInput::default())
        .unwrap();
    assert!(
        action_choices.iter().any(|c| c.value == "proxy:cmp-1"),
        "{action_choices:?}"
    );
    assert!(
        action_choices.iter().any(|c| c.value == "proxy:hk-ext"),
        "{action_choices:?}"
    );

    // Ctrl-S emits Action::SaveNodes with original: None for non-existent companion.
    let save_input = ui.key(event::KeyEvent::new(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
    ));
    assert!(matches!(
        save_input,
        Input::Run(
            Action::SaveNodes {
                ref name,
                path: Some(ref p),
                original: None,
                ..
            },
            _,
        ) if name == "proxy" && *p == companion
    ));

    // Render Nodes page in English and verify Source Selector bar with dirty dot & count.
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal.draw(|frame| ui.render(frame)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("Companion (1)"), "{text}");
        assert!(text.contains("nodes/hk.nodes.toml (1)"), "{text}");
        assert!(text.contains("●"), "{text}");
    });

    // `]` switches to external source and emits Action::ReadNodes for it;
    // dirty companion draft stays stashed in node_drafts and restores immediately on `[`.
    let next_input = ui.key(key(']'));
    assert!(matches!(
        next_input,
        Input::Run(Action::ReadNodes { ref name, path: Some(ref p) }, _) if name == "proxy" && *p == external
    ));
    assert_eq!(ui.active_node_source.as_ref(), Some(&external));
    let prev_input = ui.key(key('['));
    assert!(matches!(prev_input, Input::Idle));
    assert_eq!(ui.active_node_source.as_ref(), Some(&companion));
    assert!(ui.node_editor.as_ref().unwrap().text().contains("cmp-1"));

    // `A` opens AttachNodeFile prompt -> Action::AttachNodeFile.
    ui.key(key('A'));
    assert!(matches!(ui.prompt, Some(Prompt::AttachNodeFile)));
    let attach_input = ui.submit_prompt("nodes/sg.nodes.toml".into());
    assert!(matches!(
        attach_input,
        Input::Run(Action::AttachNodeFile { ref name, ref entry }, _) if name == "proxy" && entry == "nodes/sg.nodes.toml"
    ));

    // `X` on external source opens DetachNodeFile confirmation -> Action::DetachNodeFile.
    ui.active_node_source = Some(external.clone());
    ui.key(key('X'));
    assert!(matches!(ui.prompt, Some(Prompt::DetachNodeFile { .. })));
    let detach_input = ui.submit_prompt("yes".into());
    assert!(matches!(
        detach_input,
        Input::Run(Action::DetachNodeFile { ref name, ref path }, _) if name == "proxy" && *path == external
    ));
}

#[test]
fn nodes_subscription_chip_s_shortcut_ctrl_r_and_config_migrate_subscriptions_ui() {
    use crate::client::protocol::{NodeSourceInfo, NodeSourceKind};

    let mut ui = Ui::new(Kind::Core);
    ui.rows.push(Row {
        instance: Instance {
            name: "proxy".into(),
            kind: Kind::Core,
            config: "proxy.toml".into(),
        },
        pid: None,
        state: "Stopped".into(),
        uptime: 0,
        changed: false,
    });
    ui.active_profile = Some("proxy".into());
    ui.page = shell::NODES;

    let sub_path = PathBuf::from("/tmp/proxy.airport.nodes.toml");
    ui.node_sources_instance = Some("proxy".into());
    ui.node_sources = vec![NodeSourceInfo {
        path: sub_path.clone(),
        relative_or_name: "proxy.airport.nodes.toml".into(),
        kind: NodeSourceKind::External,
        exists: true,
        writable: true,
        outbound_count: 2,
        subscription_url: Some("https://example.com/sub".into()),
    }];
    ui.active_node_source = Some(sub_path.clone());
    ui.node_editor = Some(
        Editor::new_nodes(
            "proxy".into(),
            "[subscription]\nurl = 'https://example.com/sub'\ninterval = 3600\n"
                .into(),
        )
        .with_source_path(Some(sub_path)),
    );

    // Chip renders subscription badge in Simplified Chinese & English, plus `S` shortcut hint.
    for (lang, badge) in [
        (crate::i18n::Language::Simplified, "[订阅]"),
        (crate::i18n::Language::English, "[Sub]"),
    ] {
        crate::i18n::with_language(lang, || {
            let mut terminal =
                Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
            terminal.draw(|frame| ui.render(frame)).unwrap();
            let screen: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|c| c.symbol())
                .collect();
            assert!(screen.contains("↻"), "{screen}");
            assert!(screen.replace(' ', "").contains(badge), "{screen}");
        });
    }

    // Ctrl-R inside Nodes editor triggers UpdateSubscriptions when [subscription] exists.
    let update = ui.key(event::KeyEvent::new(
        KeyCode::Char('r'),
        KeyModifiers::CONTROL,
    ));
    assert!(matches!(
        update,
        Input::Run(Action::UpdateSubscriptions(ref name), _) if name == "proxy"
    ));

    // Pressing `S` opens Prompt::AddSubscription and submits Action::AddSubscriptionNodeFile.
    ui.key(key('S'));
    assert!(matches!(ui.prompt, Some(Prompt::AddSubscription)));
    let add_sub = ui.submit_prompt("airport https://example.com/sub".into());
    assert!(matches!(
        add_sub,
        Input::Run(
            Action::AddSubscriptionNodeFile {
                ref name,
                ref sub_name,
                ref url,
            },
            _,
        ) if name == "proxy" && sub_name == "airport" && url == "https://example.com/sub"
    ));

    // Config editor with [subscriptions] renders MigrateSubscriptions and Enter emits MigrateSubscriptions.
    ui.page = shell::PROFILES;
    let legacy_cfg = "socks5_listen = '127.0.0.1:1080'\n\n[subscriptions.legacy]\nurl = 'https://example.com/sub'\n";
    let mut cfg_editor = Editor::new("proxy".into(), legacy_cfg.into()).with_kind(Kind::Core);
    let doc = cfg_editor.document().unwrap();
    let migrate_idx = cfg_editor
        .visible_rows(&doc)
        .iter()
        .position(|r| matches!(r, crate::app::editor::editor::FlatRow::MigrateSubscriptions))
        .expect("MigrateSubscriptions row");
    cfg_editor.form.selected = migrate_idx;
    ui.editor = Some(cfg_editor);

    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut terminal =
            Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        terminal.draw(|frame| ui.render(frame)).unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(screen.contains("Migrate subscriptions to node files"), "{screen}");
    });

    let migrate = ui.key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(
        migrate,
        Input::Run(Action::MigrateSubscriptions { ref name, .. }, _) if name == "proxy"
    ));
}
