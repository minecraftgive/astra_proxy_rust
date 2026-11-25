use super::*;
fn event(bytes: &[u8], offset: u64, reset: bool) -> LogChunk {
    LogChunk::Data {
        bytes: bytes.to_vec(),
        cursor: LogCursor {
            device: "1".into(),
            inode: "2".into(),
            offset: offset.to_string(),
        },
        reset,
        skip_prefix: false,
        more: false,
    }
}
fn key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

#[test]
fn modified_log_shortcuts_do_not_run_plain_actions_or_insert_text() {
    let mut view = Viewer::new("test".into(), Settings::default());
    for modifiers in [
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
        KeyModifiers::SUPER,
    ] {
        for ch in ['m', 'v', 'r', 'w', ' ', '/'] {
            let wrap = view.settings.wrap;
            assert!(matches!(
                view.key(KeyEvent::new(KeyCode::Char(ch), modifiers)),
                Command::None
            ));
            assert!(view.browsing());
            assert!(!view.paused());
            assert_eq!(view.settings.wrap, wrap);
        }
    }
    view.key(key('m'));
    view.key(key('2'));
    view.key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::ALT));
    view.key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ));
    assert!(matches!(&view.settings.mode, Mode::MemoryLimit(text) if text == "2"));
    view.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(view.settings.memory_lines, 2);
}

#[test]
fn pause_freezes_display_while_collection_and_rotation_continue() {
    let mut view = Viewer::new("test".into(), Settings::default());
    view.settings.memory_lines = 1;
    view.push("INFO first".into());
    view.toggle_pause();
    view.push("INFO second".into());
    assert!(view.paused());
    assert_eq!(view.visible()[0].text.as_ref(), "INFO first");
    assert_eq!(view.records[0].text.as_ref(), "INFO second");
    view.apply(LogChunk::Data {
        bytes: b"WARN rotated\n".to_vec(),
        cursor: LogCursor {
            device: "1".into(),
            inode: "2".into(),
            offset: "13".into(),
        },
        reset: true,
        skip_prefix: false,
        more: false,
    });
    assert_eq!(view.visible()[0].text.as_ref(), "INFO first");
    view.toggle_pause();
    assert!(!view.paused());
    assert_eq!(view.visible()[0].text.as_ref(), "WARN rotated");
    assert!(view.settings.follow);
}
#[test]
fn search_escape_restores_query_and_control_chords_do_not_pause() {
    let mut view = Viewer::new("test".into(), Settings::default());
    view.settings.search = "original".into();
    view.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    view.paste(" changed");
    view.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(view.settings.search, "original");
    view.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(!view.paused());
}
#[test]
fn vim_log_navigation_preserves_search_input_and_level_selection() {
    let mut view = Viewer::new("proxy".into(), Settings::default());
    view.settings.vim_navigation = true;
    for index in 0..30 {
        view.push(format!("INFO {index}"));
    }
    view.key(key('g'));
    view.key(key('g'));
    assert_eq!(view.top, 0);
    view.key(key('j'));
    assert_eq!(view.top, 1);
    view.key(key('k'));
    assert_eq!(view.top, 0);
    view.key(key('l'));
    assert_eq!(view.horizontal, 8);
    view.key(key('h'));
    assert_eq!(view.horizontal, 0);
    view.key(key('G'));
    assert!(view.settings.follow);
    view.key(key('/'));
    for ch in "hjklgg".chars() {
        view.key(key(ch));
    }
    assert!(matches!(&view.settings.mode,Mode::Search(text) if text=="hjklgg"));
    view.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    view.key(key('v'));
    assert!(matches!(view.settings.mode, Mode::DisplayLevel(_)));
}
#[test]
fn memory_limit_is_editable_persistent_and_releases_old_rows_immediately() {
    let mut view = Viewer::new("proxy".into(), Settings::default());
    for i in 0..100 {
        view.push(format!("INFO {i}"));
    }
    view.key(key('m'));
    view.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    view.paste("0");
    view.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(view.records.len(), 100);
    assert!(matches!(view.settings.mode, Mode::MemoryLimit(_)));
    view.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    view.paste("3");
    view.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(view.records.len(), 3);
    assert_eq!(view.dropped, 97);
    assert_eq!(view.records.front().unwrap().text.as_ref(), "INFO 97");
    let settings = serde_json::from_slice(&serde_json::to_vec(&view.settings).unwrap()).unwrap();
    let restored = Viewer::new("proxy".into(), settings);
    assert_eq!(restored.settings.memory_lines, 3);
    view.settings.memory_lines = 100_000;
    for _ in 0..100 {
        view.push("x".repeat(64 * 1024));
    }
    assert!(view.bytes <= 2 * 1024 * 1024);
    assert!(view.records.len() <= 32);
}
#[tokio::test]
async fn real_log_stream_releases_rows_while_retaining_the_complete_local_file() {
    let fixture = crate::import::tests::Fixture::new();
    let text = (0..50)
        .map(|i| format!("INFO line {i}\n"))
        .collect::<String>();
    std::fs::create_dir_all(fixture.0.join("logs/proxy")).unwrap();
    let path = fixture.write("logs/proxy/20260101T000000.000Z.log", &text);
    let socket = fixture.0.join("management.sock");
    let listener = astra_platform::platform::LocalListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        use astra_ipc::management::{client, v2::*};
        let request: Request = client::receive(&mut stream).await.unwrap();
        assert!(matches!(
            request.body,
            RequestBody::Query(Query::LogChunk { .. })
        ));
        let bytes = std::fs::read(path).unwrap();
        let offset = bytes.len().to_string();
        client::send(
            &mut stream,
            &Response::success(
                request.id,
                ResponseBody::LogChunk(LogChunk::Data {
                    bytes,
                    cursor: LogCursor {
                        device: "1".into(),
                        inode: "1".into(),
                        offset,
                    },
                    reset: true,
                    skip_prefix: false,
                    more: false,
                }),
            ),
        )
        .await
        .unwrap();
    });
    let mut view = Viewer::new(
        "proxy".into(),
        Settings {
            memory_lines: 3,
            ..Default::default()
        },
    );
    view.set_sessions(
        vec![astra_ipc::management::v2::LogSession {
            id: "20260101T000000.000Z".into(),
            started_ms: "1767225600000".into(),
            size: text.len().to_string(),
            current: true,
        }],
        fixture.0.join("logs/proxy"),
    );
    view.connect(&socket).await.unwrap();
    for _ in 0..100 {
        view.poll();
        if view.dropped == 47 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(view.records.len(), 3);
    assert_eq!(view.dropped, 47);
    assert_eq!(std::fs::read_to_string(&view.source).unwrap(), text);
    view.stop();
    tokio::time::timeout(std::time::Duration::from_secs(2), server)
        .await
        .unwrap()
        .unwrap();
    astra_platform::platform::remove_socket(&socket);
}
#[test]
fn route_is_between_debug_and_info_in_filter_and_capture_picker() {
    let mut view = Viewer::new("proxy".into(), Settings::default());
    view.push("DEBUG debug-detail".into());
    view.push("2026-10-19T00:00:00Z ROUTE astra_route: forwarding started".into());
    view.push("INFO ready".into());
    assert_eq!(view.records[1].level, Some(LogLevel::Route));
    view.settings.min_level = Some(LogLevel::Route);
    assert_eq!(view.visible().len(), 2);
    view.settings.min_level = Some(LogLevel::Info);
    assert_eq!(view.visible().len(), 1);
    view.key(key('L'));
    view.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert!(matches!(
        view.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Command::Capture(LogLevel::Route)
    ));
    view.cancel_input();
    view.key(key('v'));
    for _ in 0..20 {
        view.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    view.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(view.settings.min_level, Some(LogLevel::Error));
}
#[test]
fn pending_level_picker_migrates_without_changing_its_selection() {
    let old =
        r#"{"filter":"","search":"","min_level":"info","follow":true,"mode":{"CaptureLevel":2}}"#;
    let settings: Settings = serde_json::from_str(old).unwrap();
    let mut view = Viewer::new("proxy".into(), settings);
    assert!(matches!(
        view.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Command::Capture(LogLevel::Info)
    ));
}
#[test]
fn fragmented_utf8_ansi_and_rotation_keep_valid_complete_lines() {
    let mut view = Viewer::new("test".into(), Settings::default());
    let text = "2026-10-18 INFO target: 中文\n".as_bytes();
    let split = text.len() - 3;
    view.apply(event(&text[..split], split as u64, true));
    assert!(view.records.is_empty());
    view.apply(event(&text[split..], text.len() as u64, false));
    assert_eq!(
        view.records[0].text.as_ref(),
        "2026-10-18 INFO target: 中文"
    );
    view.apply(event(b"\x1b[31mERROR bad\x1b[0m\n", 100, false));
    assert_eq!(view.records[1].text.as_ref(), "ERROR bad");
    assert_eq!(view.records[1].level, Some(LogLevel::Error));
    view.apply(event(b"WARN rotated\n", 13, true));
    assert_eq!(view.records.back().unwrap().text.as_ref(), "WARN rotated");
    // Following the current session, a reset means a new session began.
    assert!(view
        .records
        .iter()
        .any(|r| r.text.contains("日志会话") || r.text.contains("New log session")));
    view.settings.session = Some("20260101T000000.000Z".into());
    view.apply(event(b"E\n", 2, true));
    assert!(view
        .records
        .iter()
        .any(|r| r.text.contains("轮换") || r.text.contains("rotated")));
}
#[test]
fn search_filter_and_level_are_independent_and_follow_does_not_stop_ingestion() {
    let mut view = Viewer::new("test".into(), Settings::default());
    view.apply(event(
        "INFO alpha\nDEBUG beta ALPHA\nERROR 中文 Alpha\nplain stderr\n".as_bytes(),
        70,
        true,
    ));
    view.settings.filter = "aLpHa".into();
    assert_eq!(view.visible().len(), 3);
    view.settings.min_level = Some(LogLevel::Warn);
    assert_eq!(view.visible().len(), 1);
    assert!(view.visible()[0].text.contains("中文"));
    view.settings.filter.clear();
    assert_eq!(view.visible().len(), 2); // Unlevelled stderr remains visible.
    view.settings.min_level = None;
    view.settings.search = "beta".into();
    view.jump(false);
    assert_eq!(view.top, 1);
    assert!(!view.settings.follow);
    view.apply(event(b"INFO new\n", 80, false));
    assert_eq!(view.records.len(), 5);
    assert_eq!(view.top, 1);
    view.key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    assert!(view.settings.follow);
    view.key(key('L'));
    let Command::Capture(level) = view.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("capture choice")
    };
    assert_eq!(level, LogLevel::Info);
    assert!(view.settings.min_level.is_none());
}
#[test]
fn bounded_memory_and_pending_search_survive_settings_restore() {
    let mut view = Viewer::new("test".into(), Settings::default());
    for i in 0..6000 {
        view.push(format!("INFO line {i}"));
    }
    assert_eq!(view.records.len(), 5000);
    assert_eq!(view.dropped, 1000);
    view.key(key('/'));
    view.paste("pending 中文 search");
    let settings: Settings =
        serde_json::from_slice(&serde_json::to_vec(&view.settings).unwrap()).unwrap();
    assert!(matches!(settings.mode,Mode::Search(input) if input=="pending 中文 search"));
    view.apply(event(&vec![b'x'; 80 * 1024], 100000, false));
    assert!(view.partial.len() <= 64 * 1024);
    assert!(view.records.back().unwrap().text.contains("已截断"));
}

#[test]
fn session_picker_selects_earlier_sessions_without_persisting_the_choice() {
    use crate::input::{KeyCode, KeyEvent, KeyModifiers};
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut view = Viewer::new("proxy".into(), Settings::default());
    // Without listed sessions the picker does not open.
    assert!(matches!(view.key(key(KeyCode::Char('s'))), Command::None));
    assert!(view.browsing());
    let session = |id: &str, current| astra_ipc::management::v2::LogSession {
        id: id.into(),
        started_ms: "1767225600000".into(),
        size: "2048".into(),
        current,
    };
    view.set_sessions(
        vec![
            session("20260102T000000.000Z", true),
            session("20260101T000000.000Z", false),
        ],
        "/state/logs/proxy".into(),
    );
    assert_eq!(
        view.source,
        std::path::PathBuf::from("/state/logs/proxy/20260102T000000.000Z.log")
    );
    assert!(
        view.session_label().starts_with("会话：本次")
            || view.session_label().starts_with("Session: current")
    );
    assert_eq!(view.session_choices().len(), 2);
    view.key(key(KeyCode::Char('s')));
    assert!(matches!(view.settings.mode, Mode::Session(0)));
    view.key(key(KeyCode::Down));
    let Command::Session(Some(id)) = view.key(key(KeyCode::Enter)) else {
        panic!("An earlier session is selected by id");
    };
    assert_eq!(id, "20260101T000000.000Z");
    assert!(view.browsing());
    view.settings.session = Some(id);
    view.key(key(KeyCode::Char('s')));
    assert!(matches!(view.settings.mode, Mode::Session(1)));
    view.key(key(KeyCode::Up));
    assert!(matches!(
        view.key(key(KeyCode::Enter)),
        Command::Session(None)
    ));
    let saved = serde_json::to_value(&view.settings).unwrap();
    assert!(saved.get("session").is_none());
    // A vanished selection falls back to the current session.
    view.set_sessions(
        vec![session("20260103T000000.000Z", true)],
        "/state/logs/proxy".into(),
    );
    assert_eq!(view.settings.session, None);
}

#[test]
fn presentation_shares_text_and_reuses_unchanged_rows() {
    let mut viewer = Viewer::new("test".into(), Settings::default());
    viewer.push("INFO first".into());
    let mut cache = PresentationCache::default();
    cache.update(&viewer);
    let rows = cache.rows.clone();
    assert!(std::sync::Arc::ptr_eq(
        &rows[0].text,
        &viewer.records[0].text
    ));
    cache.update(&viewer);
    assert!(std::sync::Arc::ptr_eq(&rows, &cache.rows));
    viewer.toggle_pause();
    viewer.push("WARN second".into());
    cache.update(&viewer);
    assert_eq!(cache.rows.len(), 1);
    assert!(std::sync::Arc::ptr_eq(&rows[0].text, &cache.rows[0].text));
    let paused = cache.rows.clone();
    viewer.push("INFO third".into());
    cache.update(&viewer);
    assert!(std::sync::Arc::ptr_eq(&paused, &cache.rows));
    viewer.toggle_pause();
    viewer.settings.filter = "second".into();
    cache.update(&viewer);
    assert_eq!(cache.rows[0].text.as_ref(), "WARN second");
    assert_eq!(cache.width_chars, 11);
}

#[test]
fn presentation_ignores_status_updates_and_tracks_history_eviction() {
    let mut viewer = Viewer::new("test".into(), Settings::default());
    viewer.push("INFO a long first line".into());
    viewer.push("INFO last".into());
    let mut cache = PresentationCache::default();
    cache.update(&viewer);
    let rows = cache.rows.clone();
    viewer.apply(LogChunk::Waiting);
    cache.update(&viewer);
    assert!(std::sync::Arc::ptr_eq(&rows, &cache.rows));
    viewer.set_memory_limit("1").unwrap();
    cache.update(&viewer);
    assert_eq!(cache.rows.len(), 1);
    assert_eq!(cache.rows[0].text.as_ref(), "INFO last");
    assert_eq!(cache.width_chars, 9);
    viewer.toggle_pause();
    viewer.push("INFO current".into());
    viewer.set_follow(true);
    cache.update(&viewer);
    assert_eq!(cache.rows[0].text.as_ref(), "INFO current");
}

#[test]
fn presentation_refreshes_when_a_session_replaces_the_viewer_with_equal_revision() {
    let mut cache = PresentationCache::default();
    let mut previous = Viewer::new("proxy".into(), Settings::default());
    previous.push("INFO previous session".into());
    cache.update(&previous);
    let mut current = Viewer::new("proxy".into(), Settings::default());
    current.push("INFO current session".into());
    assert_eq!(previous.revision, current.revision);
    cache.update(&current);
    assert_eq!(cache.rows[0].text.as_ref(), "INFO current session");
}
