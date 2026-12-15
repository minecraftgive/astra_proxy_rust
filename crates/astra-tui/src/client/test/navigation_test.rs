use super::*;
use crate::client::protocol::{Instance, Row};
fn setup() -> Client {
    let mut ui = Client::new();
    ui.rows = vec![
        Row {
            instance: Instance {
                name: "other".into(),
                config: "other.toml".into(),
            },
            pid: Some(1),
            state: "Running".into(),
            uptime: 0,
            changed: false,
        },
        Row {
            instance: Instance {
                name: "edge".into(),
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
        instance: Some("other".into()),
        ..Default::default()
    };
    assert!(matches!(ui.apply_launch(&launch),Some(Action::Logs(name))if name=="other"));
    assert_eq!(ui.selected().unwrap().instance.name, "other");
    let missing = Launch {
        view: Some(View::Diagnostics),
        instance: Some("removed".into()),
        ..Default::default()
    };
    assert!(ui.apply_launch(&missing).is_none());
    assert!(ui.message.contains("removed"));
}

#[test]
fn navigation_retains_draft_and_does_not_push_history_when_returning() {
    let mut client = setup();
    client.editor = Some(
        crate::client::editor::Editor::new("edge".into(), "auto_start=true\n".into()),
    );
    client
        .editor
        .as_mut()
        .unwrap()
        .import("auto_start=false\n".into())
        .unwrap();
    client.proxies.subview = crate::client::proxies::ProxiesSubview::Nodes;
    assert!(matches!(
        client.navigate(crate::client::navigation::PROXIES),
        Input::Run(Action::ReadNodes { .. }, None)
    ));
    assert!(client.editor.is_none());
    assert_eq!(client.drafts.len(), 1);
    assert!(matches!(
        client.navigate(crate::client::navigation::CONNECTIONS),
        Input::Idle
    ));
    assert_eq!(client.page, crate::client::navigation::CONNECTIONS);
    assert!(matches!(client.navigate(99), Input::Idle));
    assert_eq!(client.page, crate::client::navigation::SETTINGS);
}

#[test]
fn rules_page_stashes_routing_drafts_detects_conflicts_and_applies_metadata() {
    let mut client = setup();
    client.activate_profile("edge".into());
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
    client.proxies.subview = crate::client::proxies::ProxiesSubview::Nodes;
    // Leaving Rules stashes the dirty routing draft separately from core.toml drafts.
    assert!(matches!(
        client.navigate(crate::client::navigation::PROXIES),
        Input::Run(Action::ReadNodes { .. }, None)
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
            persisted_change: true,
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
fn ten_pages_follow_unified_ia_order() {
    assert_eq!(PageId::ALL.len(), 10);
    assert_eq!(PageId::Overview.default_sub_page(), OVERVIEW);
    assert_eq!(PageId::Connections.default_sub_page(), CONNECTIONS);
    assert_eq!(PageId::Dns.default_sub_page(), DNS);
    assert_eq!(PageId::Logs.default_sub_page(), LOGS);
    assert_eq!(PageId::Monitor.default_sub_page(), MONITOR);
    assert_eq!(PageId::Diagnostics.default_sub_page(), DIAGNOSTICS);
    assert_eq!(PageId::Settings.default_sub_page(), SETTINGS);
}
