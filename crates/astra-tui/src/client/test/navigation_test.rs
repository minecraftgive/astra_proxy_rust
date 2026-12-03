use super::*;
use crate::client::protocol::{Instance, Row};
fn setup() -> Client {
    let mut ui = Client::new(Kind::Core);
    ui.rows = vec![
        Row {
            instance: Instance {
                name: "server".into(),
                kind: Kind::Server,
                config: "server.toml".into(),
            },
            pid: Some(1),
            state: "Running".into(),
            uptime: 0,
            changed: false,
        },
        Row {
            instance: Instance {
                name: "edge".into(),
                kind: Kind::Core,
                config: "edge.toml".into(),
            },
            pid: Some(2),
            state: "Running".into(),
            uptime: 0,
            changed: false,
        },
    ];
    ui
}
#[test]
fn startup_selects_instance_after_state_arrives_and_does_not_act_on_a_replacement() {
    let mut ui = setup();
    let launch = Launch {
        view: Some(View::Logs),
        instance: Some("server".into()),
        kind: Some(Kind::Core),
    };
    assert!(matches!(ui.apply_launch(&launch),Some(Action::Logs(name))if name=="server"));
    assert_eq!(ui.kind, Kind::Server);
    assert_eq!(ui.selected().unwrap().instance.name, "server");
    let missing = Launch {
        view: Some(View::Diagnostics),
        instance: Some("removed".into()),
        kind: Some(Kind::Core),
    };
    assert!(ui.apply_launch(&missing).is_none());
    assert!(ui.message.contains("removed"));
}

#[test]
fn navigation_retains_draft_and_does_not_push_history_when_returning() {
    let mut client = setup();
    client.editor = Some(
        crate::client::editor::Editor::new("edge".into(), "auto_start=true\n".into())
            .with_kind(Kind::Core),
    );
    client
        .editor
        .as_mut()
        .unwrap()
        .import("auto_start=false\n".into())
        .unwrap();
    assert!(matches!(
        client.navigate(crate::client::navigation::PROXIES),
        Input::Idle
    ));
    assert!(client.editor.is_none());
    assert_eq!(client.drafts.len(), 1);
    assert!(matches!(
        client.navigate(crate::client::navigation::DNS),
        Input::Idle
    ));
    assert_eq!(client.page, crate::client::navigation::DNS);
    assert!(matches!(client.navigate(99), Input::Idle));
    assert_eq!(client.page, crate::client::navigation::SETTINGS);
}

#[test]
fn rules_page_stashes_routing_drafts_detects_conflicts_and_applies_metadata() {
    let mut client = setup();
    client.kind = Kind::Core;
    assert!(matches!(
        client.navigate(crate::client::navigation::RULES),
        Input::Run(Action::ReadRouting(ref name), None) if name == "edge"
    ));
    let input = crate::client::operations::OperationInput::capture(&client);
    let prepared = input.prepare_routing(
        "edge".into(),
        "default_action='direct'\n[[rules]]\nkind='domain_suffix'\nvalue='example.test'\naction='direct'\n"
            .into(),
    );
    client.apply_operation(
        crate::client::operations::JobResult::RoutingDocument { prepared },
        &Action::ReadRouting("edge".into()),
        crate::client::operations::ApplyContext {
            same: true,
            log_target_current: true,
            background: false,
        },
    );
    assert!(client.editing_routing());
    let edited = "default_action='proxy:west'\n[[rules]]\nkind='domain_suffix'\nvalue='example.test'\naction='direct'\n";
    client
        .rule_editor
        .as_mut()
        .unwrap()
        .import(edited.into())
        .unwrap();
    // Leaving Rules stashes the dirty routing draft separately from core.toml drafts.
    assert!(matches!(
        client.navigate(crate::client::navigation::PROXIES),
        Input::Idle
    ));
    assert!(client.drafts.is_empty());
    assert_eq!(client.routing_drafts.len(), 1);
    // Returning to Rules reads disk; prepare_routing restores draft and detects disk conflict.
    assert!(matches!(
        client.navigate(crate::client::navigation::RULES),
        Input::Run(Action::ReadRouting(ref name), None) if name == "edge"
    ));
    let input = crate::client::operations::OperationInput::capture(&client);
    let conflict_disk = "default_action='block'\n".to_string();
    let prepared = input.prepare_routing("edge".into(), conflict_disk.clone());
    client.apply_operation(
        crate::client::operations::JobResult::RoutingDocument { prepared },
        &Action::ReadRouting("edge".into()),
        crate::client::operations::ApplyContext {
            same: true,
            log_target_current: true,
            background: false,
        },
    );
    let (key, _) = client.routing_draft_key("edge");
    assert!(client.routing_drafts[&key].conflict);
    assert_eq!(
        client.routing_drafts[&key].observed_disk.as_deref(),
        Some(conflict_disk.as_str())
    );
    assert!(client
        .rule_editor
        .as_ref()
        .unwrap()
        .text()
        .contains("proxy:west"));
    // Saving routing updates original and clears conflict without touching drafts.
    client.apply_operation(
        crate::client::operations::JobResult::Done {
            message: "Saved".into(),
            rows: None,
            quit: false,
        },
        &Action::SaveRouting {
            name: "edge".into(),
            original: client.rule_editor.as_ref().unwrap().original.clone(),
            text: edited.into(),
        },
        crate::client::operations::ApplyContext {
            same: true,
            log_target_current: true,
            background: false,
        },
    );
    assert_eq!(client.rule_editor.as_ref().unwrap().original, edited);
    assert!(!client.routing_drafts[&key].conflict);
}

#[test]
fn page_short_names_align_with_pages() {
    assert_eq!(PAGE_SHORT_NAMES.len(), PAGES.len());
    assert_eq!(PAGE_SHORT_NAMES[CONNECTIONS], "Conns");
    assert_eq!(PAGE_SHORT_NAMES[DNS], "DNS");
}
