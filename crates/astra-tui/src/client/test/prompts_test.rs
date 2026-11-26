use super::*;
#[test]
fn invalid_prompt_stays_open_with_exact_input_for_inline_correction() {
    let mut client = Client::new(Kind::Core);
    client.prompt(Prompt::AddName);
    let error = client
        .submit_prompt("name with spaces".into())
        .err()
        .expect("invalid name");
    assert!(matches!(error.prompt, Prompt::AddName));
    assert_eq!(error.input, "name with spaces");
    assert!(matches!(client.prompt, Some(Prompt::AddName)));
    assert_eq!(client.input, "name with spaces");
    let input = client.submit_prompt("core".into()).ok().unwrap();
    assert!(
        matches!(input,Input::Run(Action::Create {name,kind:Kind::Core},Some(origin)) if name=="core" && matches!(origin.0,Prompt::AddName) && origin.1=="core")
    );
    assert!(client.prompt.is_none());
}
#[test]
fn close_all_submission_keeps_the_confirmed_instance_and_pid() {
    let mut client = Client::new(Kind::Core);
    client.prompt(Prompt::CloseAll {
        name: "original".into(),
        pid: Some(41),
    });
    client.active_profile = Some("replacement".into());
    let input = client.submit_prompt("yes".into()).ok().unwrap();
    assert!(
        matches!(input,Input::Run(Action::Runtime{name,expected_pid:Some(41),command:astra_model::runtime::Command::Disconnect(None)},_) if name=="original")
    );
}
#[test]
fn recovery_preserves_current_draft_instead_of_replaying_a_stale_save() {
    let mut client = Client::new(Kind::Core);
    client.editor = Some(crate::client::editor::Editor::new(
        "proxy".into(),
        "auto_start=true\n".into(),
    ));
    client.fail(
        "permission denied",
        Resume::Request(Action::Save {
            name: "proxy".into(),
            original: "old".into(),
            text: "stale".into(),
        }),
    );
    assert!(matches!(
        client.recover(RecoveryAction::Continue),
        Input::Idle
    ));
    assert_eq!(client.editor.as_ref().unwrap().text(), "auto_start=true\n");
    assert!(client.recovery.is_none());
}
#[test]
fn recovery_back_preserves_draft_and_stops_session_retries() {
    let mut client = Client::new(Kind::Core);
    client.editor = Some(crate::client::editor::Editor::new(
        "proxy".into(),
        "auto_start=true\n".into(),
    ));
    client.fail("disk full", Resume::Session);
    assert!(matches!(client.recover(RecoveryAction::Back), Input::Idle));
    assert!(client.overlays.persistence_paused);
    assert!(client.editor.is_some());
    assert!(client.recovery.is_none());
}

#[test]
fn picker_submit_validates_before_dismissing_and_retains_the_draft_on_error() {
    let mut client = Client::new(Kind::Core);
    client.editor = Some(
        crate::client::editor::Editor::new("proxy".into(), "auto_start=true\n".into())
            .with_kind(Kind::Core),
    );
    client
        .prepare_node_import(
            "[[outbounds]]\ntag='edge'\nkind='socks5'\nserver='127.0.0.1:1080'\n",
            crate::client::import::MergeMode::Append,
        )
        .unwrap();
    let original = client.editor.as_ref().unwrap().text();
    client.node_transfer(crate::client::node_transfer::TransferAction::ToggleAll);
    assert!(client.submit_prompt(String::new()).is_err());
    assert!(matches!(
        client.prompt,
        Some(Prompt::ImportNodeSelection { .. })
    ));
    assert!(client.recovery.is_none());
    assert_eq!(client.editor.as_ref().unwrap().text(), original);
    client.node_transfer(crate::client::node_transfer::TransferAction::ToggleIndex(0));
    assert!(matches!(
        client.submit_prompt(String::new()),
        Ok(Input::Idle)
    ));
    assert!(client.prompt.is_none());
    assert!(client.editor.as_ref().unwrap().text().contains("edge"));
}

#[test]
fn routing_import_works_on_rule_editor_and_rules_are_rejected_in_config_modal() {
    let mut client = Client::new(Kind::Core);
    client.editor = Some(
        crate::client::editor::Editor::new("proxy".into(), "auto_start=false\n".into())
            .with_kind(Kind::Core),
    );
    assert!(matches!(
        client.editor_action(crate::client::intents::EditorAction::ImportItems { rules: true }),
        Input::Idle
    ));
    assert!(client.prompt.is_none());
    assert!(client.message.contains("Rules page"));
    client.prompt(Prompt::ImportRule(crate::client::import::MergeMode::Append));
    let Err(err) = client
        .submit_prompt("rules=[{kind='domain_exact',value='a.test',action='block'}]\n".into())
    else {
        panic!("expected rejection on config modal");
    };
    assert!(err.error.to_string().contains("Rules page"));

    client.editor = None;
    client.page = crate::client::navigation::RULES;
    client.rule_editor = Some(crate::client::editor::Editor::new_routing(
        "proxy".into(),
        "default_action='direct'\n".into(),
    ));
    client.prompt(Prompt::ImportRule(crate::client::import::MergeMode::Append));
    assert!(client
        .submit_prompt("rules=[{kind='domain_exact',value='blocked.test',action='block'}]\n".into())
        .is_ok());
    assert!(client
        .rule_editor
        .as_ref()
        .unwrap()
        .text()
        .contains("blocked.test"));

    client.prompt(Prompt::Import);
    assert!(client
        .submit_prompt(
            "[routing]\ndefault_action='block'\n[[routing.rules]]\nkind='domain_suffix'\nvalue='ads.test'\naction='block'\n".into(),
        )
        .is_ok());
    if matches!(&client.prompt, Some(Prompt::ImportConfirm { .. })) {
        assert!(client.submit_prompt("yes".into()).is_ok());
    }
    let text = client.rule_editor.as_ref().unwrap().text();
    assert!(text.contains("ads.test"));
    assert!(!text.contains("[routing]"));
}

#[test]
fn save_routing_recovery_preserves_rule_draft() {
    let mut client = Client::new(Kind::Core);
    client.page = crate::client::navigation::RULES;
    client.rule_editor = Some(crate::client::editor::Editor::new_routing(
        "proxy".into(),
        "default_action='direct'\n".into(),
    ));
    client
        .rule_editor
        .as_mut()
        .unwrap()
        .import("default_action='block'\n".into())
        .unwrap();
    client.fail(
        "permission denied",
        Resume::Request(Action::SaveRouting {
            name: "proxy".into(),
            original: "old".into(),
            text: "stale".into(),
        }),
    );
    assert!(matches!(
        client.recover(RecoveryAction::Continue),
        Input::Idle
    ));
    assert_eq!(
        client.rule_editor.as_ref().unwrap().text(),
        "default_action='block'\n"
    );
}
