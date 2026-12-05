use super::*;
#[test]
fn invalid_prompt_stays_open_with_exact_input_for_inline_correction() {
    let mut client = Client::new(Kind::Core);
    client.prompt(Prompt::AddName(Kind::Core));
    let error = client
        .submit_prompt("name with spaces".into())
        .err()
        .expect("invalid name");
    assert!(matches!(error.prompt, Prompt::AddName(Kind::Core)));
    assert_eq!(error.input, "name with spaces");
    assert!(matches!(client.prompt, Some(Prompt::AddName(Kind::Core))));
    assert!(client.prompt_error.is_some());
    assert_eq!(client.input, "name with spaces");
    let input = client.submit_prompt("core".into()).ok().unwrap();
    assert!(
        matches!(input,Input::Run(Action::Create {name,kind:Kind::Core},Some(origin)) if name=="core" && matches!(origin.0,Prompt::AddName(Kind::Core)) && origin.1=="core")
    );
    assert!(client.prompt.is_none());
    assert!(client.prompt_error.is_none());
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
fn notify_error_preserves_current_draft_and_sets_editor_banner() {
    let mut client = Client::new(Kind::Core);
    client.editor = Some(crate::client::editor::Editor::new(
        "proxy".into(),
        "auto_start=true\n".into(),
    ));
    client.notify_error("permission denied");
    assert!(client.overlays.operation_failed);
    assert_eq!(client.editor_error.as_deref(), Some("permission denied"));
    assert_eq!(
        client.editor.as_ref().unwrap().banner_error.as_deref(),
        Some("permission denied")
    );
    assert_eq!(client.editor.as_ref().unwrap().text(), "auto_start=true\n");
}

#[test]
fn overwrite_conflict_and_quit_unsaved_prompts_handle_confirmation_and_reload() {
    let mut client = Client::new(Kind::Core);
    let mut editor =
        crate::client::editor::Editor::new("proxy".into(), "old=1\n".into()).with_kind(Kind::Core);
    editor.import("new=2\n".into()).unwrap();
    client.editor = Some(editor);
    let (key, path) = client.draft_key("proxy");
    client.drafts.insert(
        key,
        crate::client::drafts::Draft {
            kind: Kind::Core,
            path,
            editor: client.editor.clone().unwrap(),
            conflict: true,
            observed_disk: Some("disk=3\n".into()),
        },
    );
    assert!(Prompt::OverwriteConflict {
        scope: crate::client::editor::EditorScope::Config,
        path: None,
    }
    .confirmation());
    assert!(Prompt::QuitUnsaved.confirmation());
    client.prompt(Prompt::OverwriteConflict {
        scope: crate::client::editor::EditorScope::Config,
        path: None,
    });
    let input = client.submit_prompt("yes".into()).unwrap();
    assert!(
        matches!(input, Input::Run(Action::Save { ref name, ref original, ref text }, _) if name == "proxy" && original == "disk=3\n" && text == "new=2\n")
    );
    client.prompt(Prompt::OverwriteConflict {
        scope: crate::client::editor::EditorScope::Config,
        path: None,
    });
    let reload = client.submit_prompt("reload".into()).unwrap();
    assert!(matches!(reload, Input::Run(Action::Read(ref name), _) if name == "proxy"));
    assert!(client.editor.is_none());
}

#[test]
fn picker_submit_validates_before_dismissing_and_retains_the_draft_on_error() {
    let mut client = Client::new(Kind::Core);
    client.page = crate::client::navigation::NODES;
    client.node_editor = Some(
        crate::client::editor::Editor::new_nodes("proxy".into(), String::new())
            .with_source_path(Some("proxy.nodes.toml".into())),
    );
    client
        .prepare_node_import(
            "[[outbounds]]\ntag='edge'\nkind='socks5'\nserver='127.0.0.1:1080'\n",
            crate::client::import::MergeMode::Append,
        )
        .unwrap();
    let original = client.node_editor.as_ref().unwrap().text();
    client.node_transfer(crate::client::node_transfer::TransferAction::ToggleAll);
    assert!(client.submit_prompt(String::new()).is_err());
    assert!(matches!(
        client.prompt,
        Some(Prompt::ImportNodeSelection { .. })
    ));
    assert_eq!(client.node_editor.as_ref().unwrap().text(), original);
    client.node_transfer(crate::client::node_transfer::TransferAction::ToggleIndex(0));
    assert!(matches!(
        client.submit_prompt(String::new()),
        Ok(Input::Idle)
    ));
    assert!(client.prompt.is_none());
    assert!(client.node_editor.as_ref().unwrap().text().contains("edge"));
}

#[test]
fn routing_import_works_on_rule_editor_and_rules_are_rejected_in_config_modal() {
    crate::client::i18n::with_language(crate::client::i18n::Language::English, || {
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
            .submit_prompt(
                "rules=[{kind='domain_exact',value='blocked.test',action='block'}]\n".into()
            )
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
    });
}

#[test]
fn save_routing_error_preserves_rule_draft_and_editor_error() {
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
    client.notify_error("permission denied");
    assert_eq!(client.editor_error.as_deref(), Some("permission denied"));
    assert_eq!(
        client.rule_editor.as_ref().unwrap().banner_error.as_deref(),
        Some("permission denied")
    );
    assert_eq!(
        client.rule_editor.as_ref().unwrap().text(),
        "default_action='block'\n"
    );
}

#[test]
fn overwrite_conflict_body_mentions_only_bound_o_key() {
    crate::client::i18n::with_language(crate::client::i18n::Language::English, || {
        let body = Prompt::OverwriteConflict {
            scope: crate::client::editor::EditorScope::Config,
            path: None,
        }
        .body()
            .expect("overwrite conflict body");
        assert!(body.contains("o overwrite"), "{body}");
        assert!(!body.contains("y/o overwrite"), "{body}");
    });
}

#[test]
fn paste_prompt_normalizes_cr_and_auto_splits_consecutive_share_links() {
    let link1 = "ss://YWVzLTEyOC1nY206cGFzcw@1.1.1.1:8388#one";
    let link2 = "vless://00000000-0000-4000-8000-000000000001@2.2.2.2:443#two";
    let mut client = Client::new(Kind::Core);

    // Consecutive pastes in ImportNode auto-prepend `\n` and normalize `\r\n` / bare `\r`.
    client.prompt(Prompt::ImportNode(crate::client::import::MergeMode::Append));
    client.paste_prompt(&format!("{link1}\r"));
    client.paste_prompt(&format!("{link2}\r\nss://YWVzLTEyOC1nY206cGFzcw@3.3.3.3:8388#three"));
    assert!(!client.input.contains('\r'));
    assert_eq!(
        client.input,
        format!("{link1}\n{link2}\nss://YWVzLTEyOC1nY206cGFzcw@3.3.3.3:8388#three")
    );

    // Consecutive pastes without trailing newline never glue links onto one line.
    client.prompt(Prompt::Import);
    client.paste_prompt(link1);
    client.paste_prompt(link2);
    assert_eq!(client.input, format!("{link1}\n{link2}"));

    // AttachNodeFile allows multiline when share links are pasted consecutively.
    client.prompt(Prompt::AttachNodeFile);
    client.paste_prompt(link1);
    client.paste_prompt(link2);
    assert_eq!(client.input, format!("{link1}\n{link2}"));
}

#[test]
fn add_subscription_prompt_parses_url_or_name_and_url() {
    let mut client = Client::new(Kind::Core);
    client.rows.push(crate::client::protocol::Row {
        instance: crate::client::protocol::Instance {
            name: "proxy".into(),
            kind: Kind::Core,
            config: "proxy.toml".into(),
        },
        pid: None,
        state: "Stopped".into(),
        uptime: 0,
        changed: false,
    });
    client.prompt(Prompt::AddSubscription);
    assert!(client.submit_prompt("ftp://bad.example/sub".into()).is_err());

    client.prompt(Prompt::AddSubscription);
    let Input::Run(Action::AddSubscriptionNodeFile { name, sub_name, url }, _) = client
        .submit_prompt("my-sub https://example.com/sub".into())
        .unwrap()
    else {
        panic!("expected AddSubscriptionNodeFile action");
    };
    assert_eq!(name, "proxy");
    assert_eq!(sub_name, "my-sub");
    assert_eq!(url, "https://example.com/sub");
}
