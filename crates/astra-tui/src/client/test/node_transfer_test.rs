use super::*;
use crate::client::{
    editor::Editor,
    protocol::{Instance, Row},
};

const NODES: &str = "[[outbounds]]\ntag='first'\nkind='socks5'\nserver='127.0.0.1:1080'\n[[outbounds]]\ntag='second'\nkind='socks5'\nserver='127.0.0.1:1081'\n";
fn client() -> Client {
    let mut client = Client::new(Kind::Core);
    client.page = crate::client::navigation::NODES;
    client.node_editor = Some(
        Editor::new_nodes(
            "proxy".into(),
            "[[outbounds]]\ntag='existing'\nkind='socks5'\nserver='127.0.0.1:1079'\n".into(),
        )
        .with_source_path(Some("first.nodes.toml".into())),
    );
    client
}
#[test]
fn semantic_import_rejects_stale_targets_and_keeps_atomic_undo() {
    let mut client = client();
    client.rows.push(Row {
        instance: Instance {
            name: "proxy".into(),
            kind: Kind::Core,
            config: "first.toml".into(),
        },
        pid: None,
        state: "Stopped".into(),
        uptime: 0,
        changed: false,
    });
    let before = client.node_editor.as_ref().unwrap().text();
    client
        .prepare_node_import(NODES, crate::client::import::MergeMode::Append)
        .unwrap();
    client.node_transfer(TransferAction::ToggleAll);
    let prompt = client.prompt.clone().unwrap();
    assert!(client.apply_node_import(&prompt).is_err());
    assert_eq!(client.node_editor.as_ref().unwrap().text(), before);
    client.node_transfer(TransferAction::ToggleAll);
    let prompt = client.prompt.clone().unwrap();
    client.node_editor.as_mut().unwrap().source_path = Some("changed.nodes.toml".into());
    assert!(client
        .apply_node_import(&prompt)
        .unwrap_err()
        .to_string()
        .contains("target changed"));
    client.node_editor.as_mut().unwrap().source_path = Some("first.nodes.toml".into());
    client.node_transfer(TransferAction::Next);
    client.node_transfer(TransferAction::Toggle);
    client.node_transfer(TransferAction::Confirm);
    assert!(client.prompt.is_none());
    assert!(!client.overlays.operation_failed);
    let edited: toml::Value =
        toml::from_str(&client.node_editor.as_ref().unwrap().text()).unwrap();
    assert_eq!(edited["outbounds"].as_array().unwrap().len(), 2);
    assert_eq!(edited["outbounds"][1]["tag"].as_str(), Some("first"));
    client.node_editor.as_mut().unwrap().restore(false).unwrap();
    assert_eq!(client.node_editor.as_ref().unwrap().text(), before);
}
#[test]
fn semantic_clipboard_failure_retains_destination_with_error() {
    let mut client = client();
    client.prompt(Prompt::ExportNodeDestination {
        text: NODES.into(),
        share: false,
        clipboard: false,
    });
    client.node_transfer(TransferAction::SwitchDestination);
    client.node_transfer_with(TransferAction::Confirm, |_| anyhow::bail!("clipboard busy"));
    assert!(client.overlays.operation_failed);
    assert!(client.message.contains("clipboard busy"));
    assert!(client
        .prompt_error
        .as_deref()
        .is_some_and(|e| e.contains("clipboard busy")));
    assert!(matches!(
        &client.prompt,
        Some(Prompt::ExportNodeDestination {
            clipboard: true,
            ..
        })
    ));
}

#[test]
fn click_selection_and_inline_submission_preserve_invalid_prompt() {
    let mut client = client();
    client
        .prepare_node_import(NODES, crate::client::import::MergeMode::Append)
        .unwrap();
    client.node_transfer(TransferAction::ToggleIndex(0));
    client.node_transfer(TransferAction::ToggleIndex(1));
    assert!(client.submit_transfer().is_err());
    assert!(
        matches!(&client.prompt, Some(Prompt::ImportNodeSelection { selected, .. }) if selected.is_empty())
    );
    client.node_transfer(TransferAction::ToggleIndex(1));
    client.submit_transfer().unwrap();
    assert!(client.prompt.is_none());
    let text = client.node_editor.as_ref().unwrap().text();
    assert!(text.contains("second"));
    assert!(!text.contains("first"));
    client.prompt(Prompt::ExportNodeDestination {
        text: NODES.into(),
        share: false,
        clipboard: false,
    });
    client.node_transfer(TransferAction::SetDestination(true));
    assert!(client
        .submit_transfer_with(|_| anyhow::bail!("clipboard busy"))
        .is_err());
    assert!(matches!(
        &client.prompt,
        Some(Prompt::ExportNodeDestination {
            clipboard: true,
            ..
        })
    ));
}

#[test]
fn selection_picker_continuous_paste_appends_and_auto_selects_new_nodes() {
    let mut client = client();
    let link1 = "ss://YWVzLTEyOC1nY206cGFzcw@1.1.1.1:8388#first-link";
    let link2 = "vless://00000000-0000-4000-8000-000000000001@2.2.2.2:443#second-link";
    let clash = "proxies:\n  - { name: clash-hk, type: socks5, server: 3.3.3.3, port: 1080 }\n";

    client
        .prepare_node_import(link1, crate::client::import::MergeMode::Append)
        .unwrap();
    client.node_transfer(TransferAction::ToggleAll); // unselect index 0 explicitly
    assert!(matches!(
        &client.prompt,
        Some(Prompt::ImportNodeSelection { candidates, selected, .. })
        if candidates.tags == ["first-link"] && selected.is_empty()
    ));

    // Pasting additional share links & Clash YAML inside ImportNodeSelection appends & selects new indices.
    client.paste_prompt(&format!("{link2}\r"));
    client.paste_prompt(clash);
    match &client.prompt {
        Some(Prompt::ImportNodeSelection {
            candidates,
            selected,
            ..
        }) => {
            assert_eq!(candidates.tags, ["first-link", "second-link", "clash-hk"]);
            assert!(selected.contains(&1));
            assert!(selected.contains(&2));
            assert!(!selected.contains(&0));
        }
        _ => panic!("expected ImportNodeSelection"),
    }

    client.submit_transfer().unwrap();
    let saved = client.node_editor.as_ref().unwrap().text();
    assert!(!saved.contains("first-link"));
    assert!(saved.contains("second-link"));
    assert!(saved.contains("clash-hk"));
}
