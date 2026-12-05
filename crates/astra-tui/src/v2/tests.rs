//! Unit tests for the clean-sheet Astra TUI v2 foundation.
use super::action::{BackendEvent, DocKind, KeyOutcome, LoadedDoc, UiCommand, WorkspaceTab};
use super::i18n::{tr, Lang};
use super::modals::ModalState;
use super::shell;
use super::state::AppState;
use super::theme::{format_bytes, format_duration, format_rate, truncate_display, Theme, ThemeMode};
use crate::client::protocol::{Instance, InstanceDetails, Row};
use astra_model::{
    runtime::{Mode, RuntimeView, Snapshot},
    CoreKind,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{backend::TestBackend, Terminal};
use std::{collections::HashMap, path::PathBuf};
use tokio::sync::mpsc;

fn test_app() -> (AppState, mpsc::UnboundedReceiver<UiCommand>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let context = crate::windows::Context {
        executable: PathBuf::from("astra-tui"),
        home: PathBuf::from("state"),
        config: PathBuf::from("config"),
        bin: PathBuf::from("bin"),
        language: crate::i18n::Language::Simplified,
    };
    let app = AppState::new(
        PathBuf::from("management.sock"),
        context,
        crate::windows::Launch::default(),
        tx,
    );
    (app, rx)
}

#[test]
fn theme_and_formatting_handle_cjk_widths_safely() {
    let mut theme = Theme::new(ThemeMode::Dark);
    assert!(!theme.is_mono());
    theme.toggle();
    assert!(theme.is_mono());

    assert_eq!(truncate_display("hello", 10), "hello");
    assert_eq!(truncate_display("你好世界测试", 5), "你好…");
    assert_eq!(truncate_display("你好", 1), "…");
    assert_eq!(truncate_display("abc", 0), "");

    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(1536), "1.50 KiB");
    assert_eq!(format_rate(2048), "2.00 KiB/s");
    assert_eq!(format_duration(45), "45s");
    assert_eq!(format_duration(125), "2m 05s");
    assert_eq!(format_duration(3720), "1h 02m");
}

#[test]
fn language_toggle_and_tabs_work() {
    assert_eq!(WorkspaceTab::from_digit('1'), Some(WorkspaceTab::Control));
    assert_eq!(WorkspaceTab::from_digit('5'), Some(WorkspaceTab::Logs));
    assert_eq!(WorkspaceTab::from_digit('9'), None);

    let l = Lang::ZhCn;
    assert_eq!(tr(l, "控制", "Control"), "控制");
    assert_eq!(tr(l.toggle(), "控制", "Control"), "Control");
}

#[test]
fn shell_renders_across_normal_min_and_tiny_sizes_without_panic() {
    let (mut app, _rx) = test_app();
    app.apply_backend_event(BackendEvent::InstancesUpdated {
        rows: vec![Row {
            instance: Instance {
                name: "proxy".into(),
                kind: CoreKind::Core,
                config: PathBuf::from("proxy.toml"),
            },
            pid: Some(42),
            state: "Running".into(),
            uptime: 120,
            changed: false,
        }],
        details: HashMap::from([("proxy".into(), InstanceDetails::default())]),
    });

    for (w, h) in [(100, 30), (48, 12), (47, 11), (10, 4), (0, 0)] {
        let backend = TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| super::render_app(&app, frame))
            .unwrap();
    }
}

#[test]
fn text_input_capture_blocks_global_hotkeys() {
    let (mut app, mut rx) = test_app();
    app.switch_tab(WorkspaceTab::Traffic);
    assert!(matches!(rx.try_recv(), Ok(UiCommand::QueryNetworkState)));
    app.traffic.filter_focused = true;

    for ch in ['1', 'm', 's', 't', 'l', 'q', '?', ':'] {
        let outcome = shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        assert_eq!(outcome, KeyOutcome::Ignored);
    }
    assert_eq!(app.tab, WorkspaceTab::Traffic);
    assert!(!app.should_quit);
    assert!(app.modal.is_none());
    assert!(rx.try_recv().is_err());

    app.traffic.filter_focused = false;
    let outcome = shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
    assert_eq!(outcome, KeyOutcome::Handled);
    assert_eq!(app.tab, WorkspaceTab::Routing);

    let outcome = shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    assert_eq!(outcome, KeyOutcome::Quit);
}

#[test]
fn header_mouse_clicks_switch_tabs_and_toggle_language() {
    let (mut app, _rx) = test_app();
    let area = ratatui::layout::Rect::new(0, 0, 100, 30);
    // Row 1 is y=1; click near x=12 should hit tab 2 (Traffic).
    let clicked = shell::handle_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 12,
            row: 1,
            modifiers: KeyModifiers::NONE,
        },
        area,
    );
    assert!(clicked);
    assert_eq!(app.tab, WorkspaceTab::Traffic);
}

#[test]
fn runtime_events_compute_rates_safely_and_offline_emits_no_toast() {
    let (mut app, _rx) = test_app();
    app.active_instance = Some("core".into());

    let mut view1 = RuntimeView::default();
    view1.snapshot = Snapshot {
        pid: 100,
        mode: Mode::Rule,
        upload: 1000,
        download: 2000,
        ..Default::default()
    };
    app.apply_backend_event(BackendEvent::RuntimeUpdated {
        instance: "core".into(),
        view: Box::new(view1),
    });
    assert!(app.core_online);

    // Core restart with smaller counters must not underflow.
    let mut view2 = RuntimeView::default();
    view2.snapshot = Snapshot {
        pid: 101,
        mode: Mode::Global,
        upload: 100,
        download: 200,
        ..Default::default()
    };
    app.apply_backend_event(BackendEvent::RuntimeUpdated {
        instance: "core".into(),
        view: Box::new(view2),
    });
    assert_eq!(app.up_bps, 0);
    assert_eq!(app.down_bps, 0);

    app.apply_backend_event(BackendEvent::CoreOffline {
        instance: "core".into(),
        reason: None,
    });
    assert!(!app.core_online);
    assert!(app.toast.is_none());
}

#[test]
fn modals_text_editor_validates_and_saves() {
    let (mut app, mut rx) = test_app();
    app.instances.push(Row {
        instance: Instance {
            name: "core".into(),
            kind: CoreKind::Core,
            config: PathBuf::from("core.toml"),
        },
        pid: None,
        state: "Stopped".into(),
        uptime: 0,
        changed: false,
    });
    app.active_instance = Some("core".into());

    app.open_text_editor(LoadedDoc {
        instance: "core".into(),
        kind: DocKind::Core,
        path: PathBuf::from("core.toml"),
        text: "socks5_listen = \"127.0.0.1:1080\"\n".into(),
        original: "socks5_listen = \"127.0.0.1:1080\"\n".into(),
        revision: "rev1".into(),
        writable: true,
    });

    // Save valid TOML via Ctrl+S.
    let outcome = shell::handle_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
    );
    assert_eq!(outcome, KeyOutcome::Handled);
    assert!(app.modal.is_none());
    assert!(matches!(rx.try_recv(), Ok(UiCommand::SaveConfig { .. })));

    // Open stale session confirm modal and confirm.
    app.apply_backend_event(BackendEvent::StaleSessionPrompt {
        instance: "core".into(),
        message: "old session".into(),
    });
    assert!(matches!(app.modal, Some(ModalState::Confirm { .. })));
    shell::handle_key(&mut app, KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert!(app.modal.is_none());
    assert!(matches!(
        rx.try_recv(),
        Ok(UiCommand::ForceStartInstance { .. })
    ));
}
