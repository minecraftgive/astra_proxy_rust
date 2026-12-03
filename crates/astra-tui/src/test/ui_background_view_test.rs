use super::*;
#[tokio::test]
async fn late_tui_log_failure_does_not_reopen_a_replaced_overlay_and_current_failure_is_visible() {
    tokio::task::LocalSet::new()
        .run_until(async {
            for switch_to_palette in [true, false] {
                let fixture = crate::import::tests::Fixture::new();
                let socket = fixture.0.join("overlay-log.sock");
                let listener = astra_platform::platform::LocalListener::bind(&socket).unwrap();
                let started = std::sync::Arc::new(tokio::sync::Notify::new());
                let release = std::sync::Arc::new(tokio::sync::Notify::new());
                let (entered, finish) = (started.clone(), release.clone());
                let server = tokio::spawn(async move {
                    use astra_ipc::management::v2::*;
                    let (stream, request) = test_rpc::next(&listener).await;
                    assert!(matches!(&request.body,RequestBody::Query(Query::LogLevel{instance}) if instance=="@tui"));
                    entered.notify_one();finish.notified().await;
                    test_rpc::error(stream,request,"TUI log unavailable in test").await;
                });
                let mut ui = Ui::new(Kind::Core);
                ui.editor = Some(Editor::new("draft".into(), "auto_start=true\n".into()));
                let draft_text = ui.editor.as_ref().unwrap().text();
                let mut jobs = Jobs::new(&socket, ui.notify.clone());
                let Input::Run(action, origin) =
                    ui.key(event::KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE))
                else {
                    panic!("log request");
                };
                jobs.start(&mut ui, action, origin.map(|origin| *origin));
                assert!(ui.tui_viewer.is_some());
                tokio::time::timeout(Duration::from_secs(3), started.notified())
                    .await
                    .unwrap();
                if switch_to_palette {
                    ui.key(event::KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE));
                }
                release.notify_one();
                server.await.unwrap();
                tokio::time::timeout(Duration::from_secs(3), async {
                    while !jobs.jobs.is_empty() {
                        jobs.poll(&mut ui).await;
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .unwrap();
                assert!(ui.tui_viewer.is_none());
                assert_eq!(ui.editor.as_ref().unwrap().text(), draft_text);
                if switch_to_palette {
                    assert!(ui.palette.is_some());
                } else {
                    assert!(ui.message.contains("TUI log unavailable in test"));
                }
                crate::i18n::with_language(crate::i18n::Language::English, || {
                    let mut terminal =
                        Terminal::new(ratatui::backend::TestBackend::new(110, 30)).unwrap();
                    terminal.draw(|frame| ui.render(frame)).unwrap();
                    let text: String = terminal
                        .backend()
                        .buffer()
                        .content
                        .iter()
                        .map(|cell| cell.symbol())
                        .collect();
                    assert!(
                        text.contains(if switch_to_palette {
                            "Commands"
                        } else {
                            "TUI log unavailable in test"
                        }),
                        "{text}"
                    );
                });
                drop(jobs);
                astra_platform::platform::remove_socket(&socket);
            }
        })
        .await;
}
#[test]
fn details_and_tui_log_capture_input_without_touching_editor() {
    let mut ui = Ui::new(Kind::Core);
    ui.editor = Some(Editor::new("draft".into(), "auto_start=true\n".into()).with_kind(Kind::Core));
    let draft = ui.editor.as_ref().unwrap().text();
    ui.tasks.records.push_back(Record {
        id: 1,
        title: "Save draft".into(),
        started: Instant::now(),
        finished: None,
        events: Default::default(),
    });
    ui.tasks
        .event(1, Progress::new("Validate configuration", "draft.toml"));
    for language in [
        crate::i18n::Language::English,
        crate::i18n::Language::Simplified,
        crate::i18n::Language::Traditional,
    ] {
        crate::i18n::with_language(language, || {
            for (width, height) in [(100, 30), (24, 8)] {
                let mut terminal =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                        .unwrap();
                ui.tasks.details = None;
                terminal.draw(|frame| ui.render(frame)).unwrap();
                assert!(ui
                    .hits
                    .borrow()
                    .iter()
                    .any(|(_, target)| matches!(target, dashboard::Target::TaskDetails)));
                ui.key(event::KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE));
                ui.paste("must not reach draft");
                terminal.draw(|frame| ui.render(frame)).unwrap();
                assert!(ui
                    .hits
                    .borrow()
                    .iter()
                    .all(|(_, target)| matches!(target, dashboard::Target::Back)));
                ui.key(event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                ui.tui_viewer = Some(logs::Viewer::new("@tui".into(), Default::default()));
                ui.paste("must not reach draft");
                terminal.draw(|frame| ui.render(frame)).unwrap();
                ui.key(event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                assert!(ui.tui_viewer.is_none());
            }
        });
    }
    assert_eq!(ui.editor.as_ref().unwrap().text(), draft);
    assert!(matches!(
        ui.key(event::KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL
        )),
        Input::Quit
    ));
}

#[test]
fn status_line_truncates_cjk_emoji_on_grapheme_boundaries_and_styles_f6() {
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = Ui::new(Kind::Core);
        ui.message = "🚀 代理配置已成功保存：🇯🇵 东京节点测试完成 👨‍👩‍👧‍👦 超长状态提示信息".into();
        ui.client.tasks.notice_message(&ui.client.message);
        for width in [20, 32, 48, 80, 120] {
            let line = ui.status_line(width);
            assert!(
                line.width() <= width as usize,
                "status_line width {} exceeded {width}",
                line.width()
            );
            let joined: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            if width >= 48 {
                assert!(joined.contains("F6 details"), "{width}: {joined}");
                let f6_span = line
                    .spans
                    .iter()
                    .find(|s| s.content.contains("F6"))
                    .expect("F6 key span");
                assert_eq!(f6_span.style.fg, Some(crate::kit::theme::FOCUS));
            }
        }
        // In-progress (Warning tone) messages keep the `⟳` icon rather than `!`.
        ui.message = "Waiting for runtime…".into();
        ui.client.tasks.verdict = None;
        let waiting: String = ui
            .status_line(80)
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(waiting.starts_with(" ⟳ "), "{waiting}");
    });
}

#[test]
fn task_details_overlay_uses_panel_badges_and_muted_timestamps() {
    use ratatui::backend::TestBackend;
    crate::i18n::with_language(crate::i18n::Language::English, || {
        let mut ui = Ui::new(Kind::Core);
        ui.tasks.records.push_back(Record {
            id: 1,
            title: "Save draft".into(),
            started: Instant::now(),
            finished: Some(Instant::now()),
            events: std::collections::VecDeque::from(["12:34:56.789 Completed · Saved".to_owned()]),
        });
        ui.tasks.records.push_back(Record {
            id: 2,
            title: "Reload core".into(),
            started: Instant::now(),
            finished: None,
            events: std::collections::VecDeque::from(["12:35:00.123 Reloading · proxy".to_owned()]),
        });
        ui.tasks.details = Some(0);
        for (width, height) in [(70, 24), (80, 24), (120, 36), (140, 40), (20, 6)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|f| ui.render(f)).unwrap();
            if width >= 70 {
                let buf = terminal.backend().buffer();
                let screen: String = buf.content.iter().map(|c| c.symbol()).collect();
                assert!(screen.contains("Task details"), "{screen}");
                assert!(screen.contains("F6 / Esc back"), "{screen}");
                assert!(screen.contains("Finished"), "{screen}");
                assert!(screen.contains("Running"), "{screen}");
                assert_eq!(buf[(0, 0)].symbol(), "╭");
            }
        }
    });
}
