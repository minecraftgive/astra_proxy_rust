use super::*;
use astra_model::runtime::{Coverage, RuntimeTelemetry, RuntimeView, Snapshot};

fn sample(boot: &str, sequence: u64, upload: u64) -> RuntimeView {
    RuntimeView {
        snapshot: Snapshot {
            pid: 42,
            upload,
            proxy_upload: upload,
            ..Default::default()
        },
        telemetry: Some(RuntimeTelemetry {
            host_boot_id: boot.into(),
            sample_sequence: sequence,
            sample_elapsed_ms: sequence * 1000,
            coverage: Coverage::Complete,
            ..Default::default()
        }),
    }
}

#[test]
fn command_replies_do_not_replace_the_host_rate_baseline() {
    let mut client = Client::new();
    client.accept_runtime_view("proxy".into(), sample("boot", 1, 100));
    client.accept_runtime_view("proxy".into(), sample("boot", 2, 200));
    assert_eq!(client.runtime.rates[0], 100);
    client.accept_runtime(
        "proxy".into(),
        Snapshot {
            pid: 42,
            upload: 250,
            proxy_upload: 250,
            ..Default::default()
        },
    );
    assert_eq!(
        client.runtime.telemetry.as_ref().unwrap().sample_sequence,
        2
    );
    client.accept_runtime_view("proxy".into(), sample("boot", 3, 300));
    assert_eq!(client.runtime.rates[0], 100);
    assert_eq!(client.runtime.history[0].len(), 2);
}

#[test]
fn telemetry_heartbeats_and_old_samples_do_not_rewrite_rates() {
    let mut client = Client::new();
    client.accept_runtime_view("proxy".into(), sample("boot", 1, 100));
    client.accept_runtime_view("proxy".into(), sample("boot", 2, 200));
    client.accept_runtime_view("proxy".into(), sample("boot", 2, 200));
    client.accept_runtime_view("proxy".into(), sample("boot", 1, 100));
    assert_eq!(client.runtime.snapshot.as_ref().unwrap().upload, 200);
    assert_eq!(client.runtime.rates[0], 100);
    assert_eq!(client.runtime.history[0].len(), 1);
    let mut stale = sample("boot", 2, 200);
    stale.telemetry.as_mut().unwrap().sample_age_ms = 3001;
    client.accept_runtime_view("proxy".into(), stale);
    assert!(!client.runtime_rates_available());
}

#[test]
fn reused_pid_on_new_host_boot_resets_rates_and_history() {
    let mut client = Client::new();
    client.accept_runtime_view("proxy".into(), sample("first", 1, 100));
    client.accept_runtime_view("proxy".into(), sample("first", 2, 200));
    client.accept_runtime_view("proxy".into(), sample("second", 1, 10));
    assert_eq!(client.runtime.rates, [0; 2]);
    assert!(client.runtime.history[0].is_empty());
    assert!(!client.runtime.rates_valid);
    client.accept_runtime_view("proxy".into(), sample("second", 2, 30));
    assert_eq!(client.runtime.rates[0], 20);
    assert!(client.runtime_rates_available());
}

#[test]
fn contract_b_drafts_activation_toggle_connect_and_command_specs() {
    use crate::client::{
        commands, navigation,
        protocol::{Action, Instance, Row},
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut client = Client::new();
    assert!(!client.has_unsaved_drafts());

    let mut editor = crate::client::editor::Editor::new("proxy".into(), "auto_start=false\n".into());
    editor.import("auto_start=true\n".into()).unwrap();
    client.editor = Some(editor);
    assert!(client.has_unsaved_drafts());

    // Dirty editor_toggle_connect saves first and schedules Start/Reload after Save completes.
    client.rows = vec![
        Row {
            instance: Instance {
                name: "proxy".into(),
                config: "proxy.toml".into(),
            },
            pid: None,
            state: "Stopped".into(),
            uptime: 0,
            changed: false,
        },
        Row {
            instance: Instance {
                name: "other".into(),
                config: "other.toml".into(),
            },
            pid: Some(7),
            state: "Running".into(),
            uptime: 0,
            changed: false,
        },
    ];
    let save_input = client.editor_toggle_connect();
    let save_action = match save_input {
        Input::Run(action @ Action::Save { .. }, None) => action,
        _ => panic!("expected dirty save before connect"),
    };
    assert_eq!(client.pending_connect.as_deref(), Some("proxy"));
    crate::client::operations::apply_operation(
        &mut client,
        crate::client::operations::JobResult::Done {
            message: "Saved".into(),
            rows: None,
            quit: false,
            persisted_change: true,
        },
        &save_action,
        crate::client::operations::ApplyContext {
            same: true,
            log_target_current: true,
            background: false,
        },
    );
    assert!(matches!(
        client.take_pending_action(),
        Some(Action::Start(name)) if name == "proxy"
    ));
    assert!(client.take_pending_action().is_none());
    assert!(!client.has_unsaved_drafts());

    // Clean editor_toggle_connect directly toggles Connect/Disconnect.
    assert!(matches!(
        client.editor_toggle_connect(),
        Input::Run(Action::Connect { name, .. }, None) if name == "proxy"
    ));

    // Unified rows() + activate_selected switches to Home on other profile.
    assert_eq!(client.rows().len(), 2);
    client.selected_profile = 1;
    let _ = client.activate_selected();
    assert_eq!(client.active_profile.as_deref(), Some("other"));
    assert_eq!(client.page, navigation::HOME);

    // Commands table & shortcut invariants.
    let settings = commands::SPECS
        .iter()
        .find(|s| s.id == commands::Id::Settings)
        .unwrap();
    assert_eq!(settings.key, ",");
    let restart = commands::SPECS
        .iter()
        .find(|s| s.id == commands::Id::Restart)
        .unwrap();
    assert_eq!(restart.key, "R");
    assert_eq!(
        commands::shortcut(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL)),
        Some(commands::Id::Palette)
    );
    assert_eq!(
        commands::shortcut(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
        Some(commands::Id::Save)
    );
    assert_eq!(
        commands::shortcut(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)),
        None
    );
    assert_eq!(
        commands::shortcut(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)),
        None
    );

    // Layout-driven navigation & Activity subview cycling.
    use crate::client::activity::ActivitySubview;
    use crate::client::layout::{ModuleId, PageId};
    assert_eq!(client.visible_pages(), PageId::ALL.to_vec());
    client
        .preferences
        .layout
        .toggle_page_visible(PageId::Doctor);
    assert!(!client.visible_pages().contains(&PageId::Doctor));
    client
        .preferences
        .layout
        .toggle_module_visible(PageId::Activity, ModuleId::Dns);
    let _ = client.navigate_top_page(PageId::Activity);
    assert_eq!(client.page, navigation::ACTIVITY);
    assert_eq!(client.activity.subview, ActivitySubview::Connections);
    let _ = client.cycle_visible_activity_subview(1);
    assert_eq!(client.activity.subview, ActivitySubview::Logs);
    let _ = client.cycle_visible_activity_subview(1);
    assert_eq!(client.activity.subview, ActivitySubview::Connections);
}
