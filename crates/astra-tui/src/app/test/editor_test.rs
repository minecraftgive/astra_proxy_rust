use super::*;
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}
fn press(editor: &mut Editor, code: KeyCode) {
    editor.key(key(code)).unwrap();
}
fn field(editor: &mut Editor, key: &str, text: &str) {
    let doc = editor.document().unwrap();
    let path = editor.form.path.clone();
    editor.focus_field(&doc, &path, key);
    assert!(
        matches!(editor.visible_rows(&doc).get(editor.form.selected), Some(FlatRow::Field{path:p,spec,..}) if p == &path && spec.key == key)
    );
    if let Some(FlatRow::Field { spec, .. }) = editor.visible_rows(&doc).get(editor.form.selected) {
        if matches!(spec.kind, Type::Boolean) {
            let current = table_at(doc.as_table(), &path)
                .and_then(|t| t.get(key))
                .map(scalar)
                .unwrap_or(spec.default.clone());
            if current != text {
                press(editor, KeyCode::Enter);
            }
            return;
        }
    }
    press(editor, KeyCode::Enter);
    editor.paste(text);
    press(editor, KeyCode::Enter);
}
fn rules() -> Editor {
    let mut editor = Editor::new_routing(
        "rules".into(),
        "default_action = \"proxy:edge\"\ndirect_local = true\n\n[[rules]]\nkind = \"domain_suffix\"\nvalue = \"example.com\"\naction = \"proxy:edge\"\n\n[[rules]]\nkind = \"geoip\"\nvalue = \"CN\"\naction = \"direct\"\n".into(),
    );
    editor.set_node_tags(vec!["edge".into()]);
    editor
}
fn native() -> Editor {
    Editor::new(
        "proxy".into(),
        "auto_start = false\nsocks5_listen = \"127.0.0.1:1080\"\nhttp_listen = \"127.0.0.1:8080\"\nconnect_timeout_secs = 15\nshutdown_timeout_secs = 2\n\n[[outbounds]]\nkind = \"native\"\ntag = \"edge\"\n[outbounds.config]\nprotocol = \"vless\"\nserver = \"your.server.example\"\nport = 443\nuuid = \"00000000-0000-0000-0000-000000000001\"\n[outbounds.config.tls]\nserver_name = \"your.server.example\"\nfingerprint = \"chrome\"\n[outbounds.config.transport]\nkind = \"xhttp\"\npath = \"/your-path\"\nmode = \"stream-one\"\n".into(),
    )
}
fn node_path() -> Path {
    vec![Part::Key("outbounds".into()), Part::Index(0)]
}
fn open_field(editor: &mut Editor, name: &str) {
    let doc = editor.document().unwrap();
    let path = editor.form.path.clone();
    editor.focus_field(&doc, &path, name);
    press(editor, KeyCode::Enter);
}
fn path(keys: &[&str]) -> Path {
    keys.iter().map(|k| Part::Key((*k).into())).collect()
}

#[test]
fn instance_auto_start_can_be_toggled_saved_and_reset_in_every_config_editor() {
    for kind in [CoreKind::Core, CoreKind::Server] {
        let legacy = crate::app::Document::template(kind).replace("auto_start = false\n", "");
        let source = format!("# Keep the instance comment\n{legacy}");
        let mut editor = Editor::new("instance".into(), source.clone()).with_kind(kind);
        let doc = editor.document().unwrap();
        editor.focus_field(&doc, &[], "auto_start");
        assert!(
            matches!(editor.visible_rows(&doc).get(editor.form.selected),
            Some(FlatRow::Field { path, spec }) if path.is_empty()
                && spec.key == "auto_start" && matches!(spec.kind, Type::Boolean)
                && spec.default == "false")
        );
        press(&mut editor, KeyCode::Enter);
        assert!(matches!(editor.form.mode, Mode::Browse));
        assert_eq!(
            editor.document().unwrap()["auto_start"].as_bool(),
            Some(true)
        );
        crate::app::Document::parse(kind, &editor.text())
            .unwrap()
            .validate_structure()
            .unwrap();
        assert!(editor.text().contains("# Keep the instance comment"));

        let mut saved = Editor::new("instance".into(), editor.text()).with_kind(kind);
        let doc = saved.document().unwrap();
        saved.focus_field(&doc, &[], "auto_start");
        press(&mut saved, KeyCode::Char(' '));
        assert_eq!(
            saved.document().unwrap()["auto_start"].as_bool(),
            Some(false)
        );
        press(&mut saved, KeyCode::Char('d'));
        assert!(saved.document().unwrap().get("auto_start").is_none());
        crate::app::Document::parse(kind, &saved.text())
            .unwrap()
            .validate_structure()
            .unwrap();
        press(&mut editor, KeyCode::Char('u'));
        assert_eq!(editor.text(), source);
    }
}
#[test]
fn legacy_subscription_opens_as_named_with_cached_group_identity() {
    let base = "# existing profile\n[subscription]\nurl='https://example.com/old' # keep\n[subscriptions.primary]\nurl='https://example.com/new'\n";
    let mut editor = Editor::new("proxy".into(), base.into());
    let doc = editor.document().unwrap();
    assert_eq!(editor.original, base);
    assert!(doc.get("subscription").is_none());
    assert_eq!(
        doc["subscriptions"]["__legacy__"]["url"].as_str(),
        Some("https://example.com/old")
    );
    assert_eq!(
        doc["proxy_groups"]["subscription"]["subscription"].as_str(),
        Some("__legacy__")
    );
    assert!(doc.to_string().contains("# keep"));
    let baseline = editor.saved_document.clone().unwrap();
    assert!(baseline.contains_key("subscriptions") && !baseline.contains_key("subscription"));
    let saved = editor.prepare_save().unwrap();
    assert_eq!(editor.original, base);
    assert_eq!(
        saved,
        crate::app::editor::export::full_config(base).unwrap()
    );
    assert_eq!(editor.prepare_save().unwrap(), saved);
    editor
        .import(saved.replace("example.com/new", "example.com/edited"))
        .unwrap();
    assert!(std::sync::Arc::ptr_eq(
        &baseline,
        editor.saved_document.as_ref().unwrap()
    ));
    editor.set_original(editor.text());
    assert_eq!(
        editor.saved_document.as_ref().unwrap()["subscriptions"]["primary"]["url"].as_str(),
        Some("https://example.com/edited")
    );
    let saved: toml::Table = toml::from_str(&saved).unwrap();
    assert!(saved.get("subscription").is_none());
    assert!(saved["proxy_groups"].get("PROXY").is_none());
}

#[test]
fn subscription_update_proxy_offers_groups_nodes_and_direct() {
    let mut editor = Editor::new("proxy".into(), "[[outbounds]]\ntag='node'\nkind='http'\nserver='127.0.0.1:1234'\n[subscriptions.remote]\nurl='https://example.com/sub'\n[proxy_groups.custom]\nmembers=['node']\n".into());
    editor.form.path = vec![
        Part::Key("subscriptions".into()),
        Part::Key("remote".into()),
    ];
    let doc = editor.document().unwrap();
    let choices = editor.reference_values(&doc, "proxy").unwrap();
    for target in ["PROXY", "DIRECT", "node", "custom"] {
        assert!(choices.contains(&target.to_owned()), "{target}");
    }
}
#[test]
fn selected_node_export_uses_the_visible_node_row() {
    let mut editor = Editor::new(
        "proxy".into(),
        "[[outbounds]]\ntag='first'\nkind='http'\nserver='127.0.0.1:1234'\n[[outbounds]]\ntag='second'\nkind='socks5'\nserver='127.0.0.1:2345'\n".into(),
    );
    let doc = editor.document().unwrap();
    editor.form.selected = editor
        .visible_rows(&doc)
        .iter()
        .position(|row| matches!(row, FlatRow::Node { label, .. } if label.contains("second")))
        .unwrap();

    assert_eq!(editor.selected_node_tag().unwrap(), "second");
    let output = editor.export_selected_node().unwrap();
    let exported: toml_edit::DocumentMut = output.parse().unwrap();
    let nodes = exported["outbounds"].as_array_of_tables().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes.get(0).unwrap()["tag"].as_str(), Some("second"));
    assert!(!output.contains("first"));
}
#[test]
fn selected_rule_export_uses_the_visible_rule_row() {
    let mut editor = Editor::new_routing(
        "rules".into(),
        "default_action='direct'\n[[rules]]\nkind='rule_set'\nvalue='ads'\naction='block'\n[[rules]]\nkind='domain_suffix'\nvalue='example.com'\naction='direct'\n[rule_sets.ads]\nbehavior='domain'\npayload=['+.ads.test']\n".into(),
    );
    let doc = editor.document().unwrap();
    editor.form.selected = editor
        .visible_rows(&doc)
        .iter()
        .position(|row| matches!(row, FlatRow::Rule { index: 1, .. }))
        .unwrap();

    assert_eq!(editor.selected_rule_index().unwrap(), 1);
    let output = editor.export_selected_rule().unwrap();
    let exported: toml_edit::DocumentMut = output.parse().unwrap();
    let rules = exported["rules"].as_array_of_tables().unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules.get(0).unwrap()["value"].as_str(), Some("example.com"));
    assert!(exported.get("rule_sets").is_none());
}
#[test]
fn selected_export_rejects_non_item_visible_rows() {
    let mut editor = Editor::new("proxy".into(), "".into());
    let doc = editor.document().unwrap();
    editor.form.selected = editor
        .visible_rows(&doc)
        .iter()
        .position(|row| matches!(row, FlatRow::Section { .. }))
        .unwrap();
    assert!(editor.selected_node_tag().is_err());
    assert!(editor.selected_rule_index().is_err());
}
#[test]
fn selected_export_rejects_child_rows() {
    let mut node_editor = Editor::new(
        "proxy".into(),
        "[[outbounds]]\ntag='node'\nkind='http'\nserver='127.0.0.1:1234'\n".into(),
    );
    node_editor.form.expanded_nodes.push(0);
    let doc = node_editor.document().unwrap();
    node_editor.form.selected = node_editor
        .visible_rows(&doc)
        .iter()
        .position(|row| matches!(row, FlatRow::Field { path, .. } if node_index(path).is_some()))
        .unwrap();
    assert!(node_editor.selected_node_tag().is_err());

    let mut rule_editor = Editor::new_routing(
        "rules".into(),
        "default_action='direct'\n[[rules]]\nkind='domain_suffix'\nvalue='example.com'\naction='direct'\n".into(),
    );
    let doc = rule_editor.document().unwrap();
    let start = rule_editor
        .visible_rows(&doc)
        .iter()
        .find_map(|row| match row {
            FlatRow::RuleGroup { start, .. } => Some(*start),
            _ => None,
        })
        .unwrap();
    rule_editor.form.selected = rule_editor
        .visible_rows(&doc)
        .iter()
        .position(|row| matches!(row, FlatRow::Field { path, .. } if item_index(path).is_some_and(|(kind, index)| kind == "rules" && index == start)))
        .unwrap();
    assert!(rule_editor.selected_rule_index().is_err());
}
#[test]
fn nested_subscription_picker_exposes_nodes_and_update_entry() {
    let mut editor = Editor::new("proxy".into(), "[subscriptions.remote]\nurl='https://example.com/sub'\n[proxy_groups.parent]\nmembers=['remote']\n".into());
    editor.set_subscription_nodes(
        [(
            "remote".into(),
            astra_model::SubscriptionNodes {
                url: "https://example.com/sub".into(),
                tags: vec!["node-a".into(), "node-b".into()],
            },
        )]
        .into_iter()
        .collect(),
    );
    editor.form.path = vec![Part::Key("proxy_groups".into()), Part::Key("parent".into())];
    let doc = editor.document().unwrap();
    assert_eq!(
        editor.reference_values(&doc, "selected").unwrap(),
        ["remote", "node-a", "node-b"]
    );
    assert_eq!(
        editor.reference_label(&doc, "selected", "node-b"),
        "remote › node-b"
    );
    assert!(editor
        .requests_subscription_update(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)));
    let rows = editor.visible_rows(&doc);
    editor.form.selected = rows
        .iter()
        .position(|row| matches!(row, FlatRow::UpdateSubscriptions))
        .unwrap();
    assert!(editor.requests_subscription_update(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
    let mut doc = doc;
    doc["subscriptions"]["remote"]["url"] = value("https://example.com/changed");
    assert_eq!(
        editor.reference_values(&doc, "selected").unwrap(),
        ["remote"]
    );
}
#[test]
fn subscription_nodes_are_read_only_source_scoped_and_hide_after_draft_url_change() {
    let mut editor=Editor::new("proxy".into(),"[subscriptions.a]\nurl='https://example.com/a'\n[subscriptions.b]\nurl='https://example.com/b'\n".into());
    let original = editor.text();
    editor.set_subscription_nodes(
        [
            (
                "a".into(),
                astra_model::SubscriptionNodes {
                    url: "https://example.com/a".into(),
                    tags: vec!["a-node".into()],
                },
            ),
            (
                "b".into(),
                astra_model::SubscriptionNodes {
                    url: "https://example.com/b".into(),
                    tags: vec!["b-node".into()],
                },
            ),
        ]
        .into_iter()
        .collect(),
    );
    let doc = editor.document().unwrap();
    let rows = editor.visible_rows(&doc);
    let at=rows.iter().position(|row|matches!(row,FlatRow::Info {path,label} if label.contains("a-node") && path==&vec![Part::Key("subscriptions".into()),Part::Key("a".into())])).unwrap();
    editor.form.selected = at;
    assert!(editor.subscription_page());
    press(&mut editor, KeyCode::Enter);
    press(&mut editor, KeyCode::Char('d'));
    assert_eq!(editor.text(), original);
    assert!(matches!(editor.form.mode, Mode::Browse));
    let mut doc = editor.document().unwrap();
    doc["subscriptions"]["a"]["url"] = value("https://example.com/new");
    editor.update(doc);
    let rows = editor.visible_rows(&editor.document().unwrap());
    assert!(!rows
        .iter()
        .any(|row| matches!(row,FlatRow::Info {label,..} if label.contains("a-node"))));
    assert!(rows
        .iter()
        .any(|row| matches!(row,FlatRow::Info {label,..} if label.contains("b-node"))));
}
#[test]
fn subscription_list_creates_multiple_named_sources_and_keeps_ownership_internal() {
    let mut editor = Editor::new("proxy".into(), "socks5_listen='127.0.0.1:1080'\n".into())
        .with_kind(CoreKind::Core);
    for name in ["primary", "backup"] {
        let doc = editor.document().unwrap();
        editor.form.selected = editor.visible_rows(&doc).iter().position(|row| matches!(row, FlatRow::AddHeader { path } if last_key(path) == Some("subscriptions"))).unwrap();
        press(&mut editor, KeyCode::Enter);
        editor.paste(name);
        press(&mut editor, KeyCode::Enter);
        assert!(matches!(&editor.form.mode, Mode::Field { key, .. } if key == "url"));
        editor.paste(&format!("https://example.com/{name}"));
        press(&mut editor, KeyCode::Enter);
    }
    let doc = editor.document().unwrap();
    assert_eq!(
        doc["subscriptions"]["primary"]["url"].as_str(),
        Some("https://example.com/primary")
    );
    assert_eq!(
        doc["subscriptions"]["backup"]["interval"].as_integer(),
        Some(3600)
    );
    assert!(editor
        .visible_rows(&doc)
        .iter()
        .any(|row| matches!(row, FlatRow::Field { spec, .. } if spec.key == "import_groups")));
    assert_eq!(
        doc["proxy_groups"]["primary"]["subscription"].as_str(),
        Some("primary")
    );
    assert_eq!(
        doc["proxy_groups"]["primary"]["include_in_proxy"].as_bool(),
        Some(true)
    );
    let path = vec![
        Part::Key("proxy_groups".into()),
        Part::Key("primary".into()),
    ];
    assert!(editor
        .schema_rows(&doc, &path)
        .iter()
        .any(|row| matches!(row, Row::Field(spec) if spec.key == "include_in_proxy")));
    let mut saved = editor.clone();
    saved.normalize();
    assert_eq!(saved.text(), editor.text());
}
#[test]
fn node_references_filter_complete_select_cancel_and_follow_draft_tags() {
    let mut e = Editor::new("proxy".into(), "[[outbounds]]\nkind='socks5'\ntag='edge-a'\nserver='127.0.0.1:1'\n[[outbounds]]\nkind='socks5'\ntag='中文节点'\nserver='127.0.0.1:2'\n[[outbounds]]\nkind='socks5'\ntag='caller'\nserver='127.0.0.1:3'\ndialer_proxy='edge-a'\n".into()).with_kind(CoreKind::Core);
    e.form.path = vec![Part::Key("outbounds".into()), Part::Index(2)];
    open_field(&mut e, "dialer_proxy");
    e.paste("中文");
    press(&mut e, KeyCode::Tab);
    assert!(matches!(&e.form.mode, Mode::Field {input,..} if input.text=="中文节点"));
    press(&mut e, KeyCode::Esc);
    assert_eq!(
        e.document().unwrap()["outbounds"][2]["dialer_proxy"].as_str(),
        Some("edge-a")
    );
    open_field(&mut e, "dialer_proxy");
    e.paste("中文");
    press(&mut e, KeyCode::Down);
    let mut restored = e.clone();
    let saved = restored.prepare_save().unwrap();
    assert_eq!(
        saved.parse::<DocumentMut>().unwrap()["outbounds"][2]["dialer_proxy"].as_str(),
        Some("中文节点")
    );
    restored.form.path = node_path();
    field(&mut restored, "tag", "renamed");
    restored.form.path = vec![Part::Key("outbounds".into()), Part::Index(2)];
    let values = restored
        .reference_values(&restored.document().unwrap(), "dialer_proxy")
        .unwrap();
    assert!(values.contains(&"renamed".into()));
    assert!(!values.contains(&"edge-a".into()));
}
#[test]
fn route_actions_accept_picked_or_short_tags_and_keep_explicit_manual_values() {
    let mut e = Editor::new_routing(
        "rules".into(),
        "default_action='direct'\n[[rules]]\nkind='domain_exact'\nvalue='a.test'\naction='direct'\n"
            .into(),
    );
    e.set_node_tags(vec!["edge".into(), "proxy:edge".into(), "other".into()]);
    e.form.path = vec![];
    open_field(&mut e, "default_action");
    e.paste("ed");
    press(&mut e, KeyCode::Down);
    press(&mut e, KeyCode::Enter);
    assert_eq!(
        e.document().unwrap()["default_action"].as_str(),
        Some("proxy:edge")
    );
    e.form.path = vec![Part::Key("rules".into()), Part::Index(0)];
    field(&mut e, "action", "other");
    assert_eq!(
        e.document().unwrap()["rules"][0]["action"].as_str(),
        Some("proxy:other")
    );
    field(&mut e, "action", "proxy:edge");
    assert_eq!(
        e.document().unwrap()["rules"][0]["action"].as_str(),
        Some("proxy:edge")
    );
    field(&mut e, "action", "proxy:external-unregistered");
    assert_eq!(
        e.document().unwrap()["rules"][0]["action"].as_str(),
        Some("proxy:external-unregistered")
    );
    let text = e.text();
    e.import(text).unwrap();
    assert_eq!(e.scope, EditorScope::Routing);
    assert_eq!(e.node_tags.len(), 3);
}
#[test]
fn default_proxy_dynamic_candidates_and_empty_explicit_members_are_editable() {
    let mut e=Editor::new("p".into(),"socks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='socks5'\ntag='JP-a'\nserver='127.0.0.1:1081'\n[[outbounds]]\nkind='socks5'\ntag='US-b'\nserver='127.0.0.1:1082'".into());
    e.form.path = vec![Part::Key("proxy_groups".into()), Part::Key("PROXY".into())];
    let doc = e.document().unwrap();
    assert_eq!(
        doc["proxy_groups"]["PROXY"]["include_all"].as_bool(),
        Some(true)
    );
    assert_eq!(
        e.reference_values(&doc, "selected").unwrap(),
        ["JP-a", "US-b"]
    );
    field(&mut e, "filter", "^JP-");
    assert_eq!(
        e.reference_values(&e.document().unwrap(), "selected")
            .unwrap(),
        ["JP-a"]
    );
    field(&mut e, "selected", "JP-a");
    let doc = e.document().unwrap();
    let path = e.form.path.clone();
    e.focus_field(&doc, &path, "members");
    press(&mut e, KeyCode::Enter);
    press(&mut e, KeyCode::Enter);
    assert!(e.document().unwrap()["proxy_groups"]["PROXY"]["members"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        e.document().unwrap()["proxy_groups"]["PROXY"]["selected"].as_str(),
        Some("JP-a")
    );
    assert!(e.key(key(KeyCode::Char('r'))).is_err());
}
#[test]
fn member_picker_finds_members_without_toggling_them() {
    let mut e = Editor::new("p".into(), "socks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='socks5'\ntag='tokyo-1'\nserver='127.0.0.1:1081'\n[[outbounds]]\nkind='socks5'\ntag='osaka'\nserver='127.0.0.1:1082'\n[[outbounds]]\nkind='socks5'\ntag='tokyo-2'\nserver='127.0.0.1:1083'".into());
    let path = vec![Part::Key("proxy_groups".into())];
    e.form.selected = e
        .visible_rows(&e.document().unwrap())
        .iter()
        .position(|r| r.path() == path)
        .unwrap();
    press(&mut e, KeyCode::Char('n'));
    e.paste("jp");
    press(&mut e, KeyCode::Enter);
    let at = |e: &Editor| match &e.form.mode {
        Mode::Members {
            options, cursor, ..
        } => options[*cursor].clone(),
        _ => panic!("expected picker"),
    };
    press(&mut e, KeyCode::Char('/'));
    // j, k and Space are query text while finding.
    for c in "osaka".chars() {
        press(&mut e, KeyCode::Char(c));
    }
    assert_eq!(at(&e), "osaka");
    assert!(matches!(&e.form.mode, Mode::Members { find: Some(q), .. } if q == "osaka"));
    for _ in 0.."osaka".len() {
        press(&mut e, KeyCode::Backspace);
    }
    for c in "tokyo".chars() {
        press(&mut e, KeyCode::Char(c));
    }
    assert_eq!(at(&e), "tokyo-1");
    press(&mut e, KeyCode::Down);
    assert_eq!(at(&e), "tokyo-2");
    press(&mut e, KeyCode::Enter);
    // The picker stays open; Space now toggles the found member.
    press(&mut e, KeyCode::Char(' '));
    press(&mut e, KeyCode::Enter);
    assert_eq!(
        e.document().unwrap()["proxy_groups"]["jp"]["members"][0].as_str(),
        Some("tokyo-2")
    );
}
#[test]
fn new_proxy_group_opens_member_picker_and_is_available_as_dialer() {
    let mut e=Editor::new("p".into(),"socks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='socks5'\ntag='a'\nserver='127.0.0.1:1081'".into());
    let path = vec![Part::Key("proxy_groups".into())];
    e.form.selected = e
        .visible_rows(&e.document().unwrap())
        .iter()
        .position(|r| r.path() == path)
        .unwrap();
    press(&mut e, KeyCode::Char('n'));
    e.paste("my-group");
    press(&mut e, KeyCode::Enter);
    if let Mode::Members {
        options, cursor, ..
    } = &mut e.form.mode
    {
        *cursor = options.iter().position(|v| v == "a").unwrap();
    } else {
        panic!("expected picker");
    }
    press(&mut e, KeyCode::Char(' '));
    press(&mut e, KeyCode::Enter);
    e.form.path = node_path();
    assert!(e
        .reference_values(&e.document().unwrap(), "dialer_proxy")
        .unwrap()
        .contains(&"my-group".into()));
    field(&mut e, "dialer_proxy", "my-group");
    assert_eq!(
        e.document().unwrap()["proxy_groups"]["my-group"]["members"][0].as_str(),
        Some("a")
    );
}
#[test]
fn direct_and_reject_groups_are_built_in_editable_and_protected() {
    let mut e = Editor::new("p".into(), "socks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='socks5'\ntag='a'\nserver='127.0.0.1:1081'".into())
        .with_kind(CoreKind::Core);
    let doc = e.document().unwrap();
    assert_eq!(
        doc["proxy_groups"]["DIRECT"]["members"][0].as_str(),
        Some("DIRECT")
    );
    assert_eq!(
        doc["proxy_groups"]["REJECT"]["members"][0].as_str(),
        Some("REJECT")
    );
    let direct = vec![Part::Key("proxy_groups".into()), Part::Key("DIRECT".into())];
    e.reveal(&doc, &direct, true);
    let header = e
        .visible_rows(&doc)
        .iter()
        .position(|row| matches!(row, FlatRow::Section { path, .. } if path == &direct))
        .unwrap();
    for code in [KeyCode::Char('r'), KeyCode::Char('d')] {
        e.form.selected = header;
        assert!(e.key(key(code)).is_err());
        e.focus_field(&doc, &direct, "members");
        assert!(e.key(key(code)).is_err());
        assert_eq!(
            e.document().unwrap()["proxy_groups"]["DIRECT"]["members"][0].as_str(),
            Some("DIRECT")
        );
    }
    // Its own terminal outbound stays selectable next to the nodes.
    let doc = e.document().unwrap();
    e.focus_field(&doc, &direct, "members");
    press(&mut e, KeyCode::Enter);
    let Mode::Members {
        options, cursor, ..
    } = &mut e.form.mode
    else {
        panic!("expected picker");
    };
    assert!(options.contains(&"DIRECT".into()) && options.contains(&"a".into()));
    *cursor = options.iter().position(|v| v == "a").unwrap();
    press(&mut e, KeyCode::Char(' '));
    press(&mut e, KeyCode::Enter);
    assert_eq!(
        e.document().unwrap()["proxy_groups"]["DIRECT"]["members"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // Rule actions keep direct / block rather than repeating proxy:DIRECT.
    let mut r = rules();
    r.set_node_tags(
        ["edge", "DIRECT", "Alpha", "REJECT", "PROXY", "edge"]
            .map(String::from)
            .into(),
    );
    r.form.path = vec![Part::Key("rules".into()), Part::Index(0)];
    let values = r
        .reference_values(&r.document().unwrap(), "action")
        .unwrap();
    assert_eq!(
        values,
        [
            "direct",
            "block",
            "proxy:PROXY",
            "proxy:Alpha",
            "proxy:edge"
        ]
    );
    for (input, expected) in [
        ("DIRECT", "direct"),
        ("proxy:REJECT", "block"),
        ("PROXY", "proxy:PROXY"),
    ] {
        field(&mut r, "action", input);
        assert_eq!(
            r.document().unwrap()["rules"][0]["action"].as_str(),
            Some(expected)
        );
    }
}
#[test]
fn changing_rule_kind_uses_real_references_and_resets_incompatible_values() {
    let mut e = Editor::new_routing("rules".into(), "default_action='direct'\n[[rules]]\nkind='domain_regex'\nvalue='^rx[0-9]+$'\naction='block'\n[rule_sets.ads]\npayload=[]\n".into());
    e.form.path = vec![Part::Key("rules".into()), Part::Index(0)];
    field(&mut e, "kind", "domain_exact");
    assert_eq!(
        e.document().unwrap()["rules"][0]["value"].as_str(),
        Some("example.com")
    );
    field(&mut e, "kind", "domain_pattern");
    assert_eq!(
        e.document().unwrap()["rules"][0]["value"].as_str(),
        Some("*.example.com")
    );
    field(&mut e, "kind", "rule_set");
    assert_eq!(
        e.document().unwrap()["rules"][0]["value"].as_str(),
        Some("ads")
    );
    assert_eq!(
        e.document().unwrap()["rules"][0]["action"].as_str(),
        Some("block")
    );
    let mut e = Editor::new_routing("rules".into(), "default_action='direct'\n[[rules]]\nkind='domain_exact'\nvalue='example.com'\naction='block'".into());
    e.form.path = vec![Part::Key("rules".into()), Part::Index(0)];
    let before = e.text();
    open_field(&mut e, "kind");
    e.paste("rule_set");
    assert!(e.commit_field().is_err());
    assert_eq!(e.text(), before);
}
#[test]
fn rule_set_network_and_enum_fields_share_filter_and_completion() {
    let mut e = Editor::new_routing("rules".into(), "default_action='direct'\n[[rules]]\nkind='rule_set'\nvalue='old'\naction='direct'\n[rule_sets.local]\npayload=[]\n[rule_sets.remote]\npayload=[]\n".into());
    e.form.path = vec![Part::Key("rules".into()), Part::Index(0)];
    open_field(&mut e, "value");
    e.paste("loc");
    press(&mut e, KeyCode::Tab);
    press(&mut e, KeyCode::Enter);
    assert_eq!(
        e.document().unwrap()["rules"][0]["value"].as_str(),
        Some("local")
    );
    open_field(&mut e, "kind");
    e.paste("netw");
    press(&mut e, KeyCode::Tab);
    press(&mut e, KeyCode::Enter);
    assert_eq!(
        e.document().unwrap()["rules"][0]["kind"].as_str(),
        Some("network")
    );
    open_field(&mut e, "value");
    e.paste("u");
    press(&mut e, KeyCode::Down);
    press(&mut e, KeyCode::Enter);
    assert_eq!(
        e.document().unwrap()["rules"][0]["value"].as_str(),
        Some("udp")
    );
    open_field(&mut e, "value");
    e.paste("no-match");
    press(&mut e, KeyCode::Tab);
    assert!(matches!(&e.form.mode,Mode::Field{input,..} if input.text=="no-match"));
    press(&mut e, KeyCode::Esc);
}
#[test]
fn each_proxy_group_saves_its_own_adapter_without_changing_tun() {
    let mut editor = Editor::new("proxy".into(), "[tun]\nauto_interface=true\n[proxy_groups.one]\nmembers=['DIRECT']\n[proxy_groups.two]\nmembers=['DIRECT']\n".into());
    for (group, adapter) in [("one", "Ethernet"), ("two", "虚拟网卡 VPN")] {
        editor.form.path = path(&["proxy_groups", group]);
        let doc = editor.document().unwrap();
        editor.focus_field(&doc, &editor.form.path.clone(), "interface");
        press(&mut editor, KeyCode::Enter);
        editor.interfaces = vec!["Ethernet".into(), "虚拟网卡 VPN".into()];
        editor.paste(adapter);
        press(&mut editor, KeyCode::Enter);
    }
    let doc = editor.document().unwrap();
    assert_eq!(
        doc["proxy_groups"]["one"]["interface"].as_str(),
        Some("Ethernet")
    );
    assert_eq!(
        doc["proxy_groups"]["two"]["interface"].as_str(),
        Some("虚拟网卡 VPN")
    );
    assert!(doc["proxy_groups"]["one"].get("auto_interface").is_none());
    assert!(doc["tun"].get("interface").is_none());
    assert!(doc["tun"].get("auto_interface").is_none());
    editor.form.path = path(&["proxy_groups", "one"]);
    field(&mut editor, "interface", "");
    let doc = editor.document().unwrap();
    assert!(doc["proxy_groups"]["one"].get("interface").is_none());
    assert_eq!(
        doc["proxy_groups"]["two"]["interface"].as_str(),
        Some("虚拟网卡 VPN")
    );
}
#[test]
fn proxy_modes_and_route_lists_keep_toml_types() {
    let mut e = native();
    field(&mut e, "watch_config", "true");
    e.form.path = path(&["tun"]);
    field(&mut e, "routes", "[\"0.0.0.0/1\", \"128.0.0.0/1\"]");
    e.form.path = path(&["egress"]);
    let interface = astra_platform::client_os::network_interfaces::names(None)
        .unwrap()
        .into_iter()
        .next()
        .unwrap_or_else(|| "auto".into());
    field(&mut e, "interface", &interface);
    if cfg!(target_os = "macos") {
        e.form.path = path(&["system_proxy"]);
        field(&mut e, "services", "[\"Wi-Fi\"]");
    }
    let parsed: toml::Value = toml::from_str(&e.text()).unwrap();
    assert_eq!(parsed["watch_config"].as_bool(), Some(true));
    assert_eq!(parsed["tun"]["routes"].as_array().unwrap().len(), 2);
    assert_eq!(parsed["egress"]["interface"].as_str(), Some(interface.as_str()));
    #[cfg(target_os = "macos")]
    assert_eq!(
        parsed["system_proxy"]["services"][0].as_str(),
        Some("Wi-Fi")
    );
}
#[test]
fn process_bindings_section_is_labeled_for_windows_only() {
    use astra_model::document::Platform;

    let doc = r"[process_bindings.'C:\Apps\browser.exe']
kind = 'direct'"
        .parse()
        .unwrap();
    for platform in [
        Platform::Windows,
        Platform::Linux,
        Platform::Macos,
        Platform::Other,
    ] {
        let rows = crate::app::schema::rows_for(&doc, &[], CoreKind::Core, platform, |key| {
            crate::app::i18n::translate(key, crate::app::i18n::Language::English)
        });
        let label = rows.iter().find_map(|row| match row {
            Row::Group { key, label } if key == "process_bindings" => Some(label.as_str()),
            _ => None,
        });
        assert_eq!(
            label,
            (platform == Platform::Windows).then_some("Per-app proxy (Windows only)")
        );
    }
}

#[test]
fn hidden_platform_fields_are_preserved_and_not_reintroduced() {
    let mut e = Editor::new("proxy".into(), "# preserve platform settings\nsocks5_listen = '127.0.0.1:1080'\n[tproxy]\nlisten = '127.0.0.1:7893'\n[redirect]\nlisten = '127.0.0.1:7894'\n[system_proxy]\nservices = ['Wi-Fi']\n".into());
    let platform = astra_model::document::Platform::current();
    let doc = e.document().unwrap();
    let rows = e.visible_rows(&doc);
    for key in ["tproxy", "redirect"] {
        assert_eq!(
            rows.iter().any(
                |row| matches!(row, FlatRow::Section { path, .. } if last_key(path) == Some(key))
            ),
            platform.option(None, key)
        );
    }
    let services = e.schema_rows(&doc, &path(&["system_proxy"]));
    assert_eq!(
        services
            .iter()
            .any(|row| matches!(row, Row::Field(spec) if spec.key == "services")),
        platform.option(Some("system_proxy"), "services")
    );
    field(&mut e, "watch_config", "true");
    let saved = e.prepare_save().unwrap();
    let parsed: toml::Value = toml::from_str(&saved).unwrap();
    assert_eq!(parsed["tproxy"]["listen"].as_str(), Some("127.0.0.1:7893"));
    assert_eq!(
        parsed["redirect"]["listen"].as_str(),
        Some("127.0.0.1:7894")
    );
    assert_eq!(
        parsed["system_proxy"]["services"][0].as_str(),
        Some("Wi-Fi")
    );
    assert!(saved.starts_with("# preserve platform settings"));
}
#[test]
fn core_schema_excludes_legacy_routing_fields() {
    let mut e = Editor::new("custom".into(), "socks5_listen = '127.0.0.1:1080'\n".into());
    let doc = e.document().unwrap();
    assert!(e.is_core(&doc));
    let rows = e.schema_rows(&doc, &[]);
    assert!(!rows
        .iter()
        .any(|r| matches!(r, Row::Field(s) if s.key == "rule_socket")));
    assert!(!rows
        .iter()
        .any(|r| matches!(r, Row::Group { key, .. } if key == "routing")));
    field(&mut e, "auto_start", "true");
    let parsed: toml::Value = toml::from_str(&e.text()).unwrap();
    assert_eq!(parsed["auto_start"].as_bool(), Some(true));
    assert!(parsed.get("rule_socket").is_none());
}
#[test]
fn quic_node_forms_offer_only_their_supported_tls_settings() {
    for (protocol, expected) in [
        ("tuic", vec!["server_name", "ca_file"]),
        ("hysteria2", vec!["server_name"]),
    ] {
        let mut editor = Editor::new(
            "proxy".into(),
            format!(
            "[[outbounds]]\nkind='native'\ntag='node'\n[outbounds.config]\nprotocol='{protocol}'\n"
        ),
        );
        editor.form.path = node_path();
        editor.form.path.extend(path(&["config"]));
        let doc = editor.document().unwrap();
        assert!(!editor
            .rows(&doc)
            .iter()
            .any(|row| matches!(row, Row::Group { key, .. } if key == "transport")));
        editor.form.path.extend(path(&["tls"]));
        let fields: Vec<_> = editor
            .rows(&doc)
            .into_iter()
            .filter_map(|row| match row {
                Row::Field(field) => Some(field.key),
                _ => None,
            })
            .collect();
        assert_eq!(fields, expected);
    }
}

#[test]
fn transport_editor_offers_options_for_the_selected_kind() {
    let mut editor = native();
    editor.form.path = node_path();
    editor.form.path.extend(path(&["config", "transport"]));
    field(&mut editor, "host", "upstream.test");
    field(&mut editor, "kind", "grpc");
    let doc = editor.document().unwrap();
    let transport = table_at(doc.as_table(), &editor.form.path).unwrap();
    assert_eq!(
        transport.get("host").and_then(Item::as_str),
        Some("upstream.test")
    );
    assert!(transport.get("path").is_none());
    assert!(transport.get("mode").is_none());
    assert!(!editor
        .rows(&doc)
        .iter()
        .any(|row| matches!(row, Row::Group { key, .. } if key == "headers")));
    field(&mut editor, "service_name", "EdgeService");
    field(&mut editor, "kind", "tcp");
    let doc = editor.document().unwrap();
    assert_eq!(
        table_at(doc.as_table(), &editor.form.path).unwrap().len(),
        1
    );
    assert!(matches!(editor.rows(&doc).as_slice(), [Row::Field(spec)] if spec.key == "kind"));
}

#[test]
fn vless_encryption_and_distinct_tls_pins_are_editable_and_round_trip() {
    let mut e = native();
    let mut config_path = node_path();
    config_path.push(Part::Key("config".into()));
    e.form.path = config_path.clone();
    let encryption = "mlkem768x25519plus.native.0rtt.AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA";
    field(&mut e, "encryption", encryption);
    let mut tls_path = config_path.clone();
    tls_path.push(Part::Key("tls".into()));
    e.form.path = tls_path.clone();
    field(&mut e, "fingerprint", "chrome");
    let pin = "11".repeat(32);
    field(&mut e, "cert_pin_sha256", &pin);
    let mut transport_path = config_path.clone();
    transport_path.push(Part::Key("transport".into()));
    e.form.path = transport_path.clone();
    field(&mut e, "mode", "auto");
    let parsed: toml::Value = toml::from_str(&e.text()).unwrap();
    let config = &parsed["outbounds"][0]["config"];
    assert_eq!(config["encryption"].as_str(), Some(encryption));
    assert_eq!(config["tls"]["fingerprint"].as_str(), Some("chrome"));
    assert_eq!(
        config["tls"]["cert_pin_sha256"].as_str(),
        Some(pin.as_str())
    );
    assert_eq!(config["transport"]["mode"].as_str(), Some("auto"));
    let restored = Editor::new("proxy".into(), e.text());
    let doc = restored.document().unwrap();
    let tls_fields = restored.schema_rows(&doc, &tls_path);
    assert!(tls_fields.iter().any(|r| matches!(r, Row::Field(spec) if spec.key == "fingerprint" && spec.label.contains("客户端"))));
    assert!(tls_fields.iter().any(|r| matches!(r, Row::Field(spec) if spec.key == "cert_pin_sha256" && spec.label.contains("SHA-256"))));
}
#[test]
fn strings_are_escaped_and_comments_are_preserved() {
    let mut e = Editor::new_routing(
        "rules".into(),
        "# keep header\ngeoip_database = \"/tmp/a.mmdb\" # keep inline\ndefault_action = \"direct\"\n"
            .into(),
    );
    e.form.path = vec![];
    let original = e.text();
    assert_eq!(e.prepare_save().unwrap(), original);
    field(&mut e, "geoip_database", "/tmp/中文 \"quoted\".mmdb");
    assert!(e.text().contains("# keep header\n"), "{}", e.text());
    assert!(e.text().contains("# keep inline"));
    assert_eq!(
        e.document().unwrap()["geoip_database"].as_str(),
        Some("/tmp/中文 \"quoted\".mmdb")
    );
}
#[test]
fn typed_numbers_reject_invalid_values_and_keep_pending_input_for_retry() {
    let mut e = Editor::new(
        "proxy".into(),
        "socks5_listen = '127.0.0.1:1080'\nmax_connections = 8\n".into(),
    );
    let doc = e.document().unwrap();
    e.form.selected = e
        .rows(&doc)
        .iter()
        .position(|r| matches!(r,Row::Field(s) if s.key == "max_connections"))
        .unwrap();
    press(&mut e, KeyCode::Enter);
    e.paste("0");
    assert!(e.key(key(KeyCode::Enter)).is_ok());
    assert_eq!(
        e.document().unwrap()["max_connections"].as_integer(),
        Some(8)
    );
    assert!(matches!(
        &e.form.mode,
        Mode::Field {
            input,
            error: Some(err),
            ..
        } if input.text == "0" && !err.is_empty()
    ));
    e.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(matches!(
        &e.form.mode,
        Mode::Field {
            input,
            error: None,
            ..
        } if input.text.is_empty()
    ));
    e.paste("16");
    press(&mut e, KeyCode::Enter);
    assert_eq!(
        e.document().unwrap()["max_connections"].as_integer(),
        Some(16)
    );
}
#[test]
fn multi_rule_moves_preserve_order_and_undo() {
    let mut e = Editor::new_routing(
        "rules".into(),
        format!(
            "default_action='direct'\n{}",
            (0..5)
                .map(|i| format!(
                    "[[rules]]\nkind='domain'\nvalue='{i}.example'\naction='direct'\n"
                ))
                .collect::<String>()
        ),
    );
    let original = e.text();
    e.form.marked_rules = vec![1, 3];
    e.focus_item(&e.document().unwrap(), "rules", 1);
    press(&mut e, KeyCode::Char('K'));
    let values = |e: &Editor| {
        e.document().unwrap()["rules"]
            .as_array_of_tables()
            .unwrap()
            .iter()
            .map(|r| r["value"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        values(&e),
        [
            "1.example",
            "0.example",
            "3.example",
            "2.example",
            "4.example"
        ]
    );
    assert_eq!(e.form.marked_rules, vec![0, 2]);
    e.focus_item(&e.document().unwrap(), "rules", 4);
    press(&mut e, KeyCode::Char('m'));
    assert_eq!(
        values(&e),
        [
            "0.example",
            "2.example",
            "1.example",
            "3.example",
            "4.example"
        ]
    );
    e.restore(false).unwrap();
    e.restore(false).unwrap();
    assert_eq!(e.text(), original);
    assert!(e.form.marked_rules.is_empty());
    e.form.marked_rules = vec![1, 2];
    e.move_marked_rules(None, true).unwrap();
    assert_eq!(
        values(&e),
        [
            "0.example",
            "3.example",
            "1.example",
            "2.example",
            "4.example"
        ]
    );
}
#[test]
fn new_process_rule_is_inserted_before_the_selected_rule_and_checks_each_field() {
    let mut e = rules();
    let path = vec![Part::Key("rules".into()), Part::Index(0)];
    e.focus_field(&e.document().unwrap(), &path, "action");
    press(&mut e, KeyCode::Char('n'));
    e.paste("process_path");
    press(&mut e, KeyCode::Enter);
    assert!(matches!(&e.form.mode, Mode::Field { key, .. } if key == "value"));
    let before = e.text();
    e.paste("relative.exe");
    press(&mut e, KeyCode::Enter);
    assert!(matches!(&e.form.mode, Mode::Field { key, error: Some(_), .. } if key == "value"));
    assert_eq!(e.text(), before);
    e.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))
        .unwrap();
    e.paste("C:/Apps/Test App/program.exe");
    press(&mut e, KeyCode::Enter);
    assert!(matches!(&e.form.mode, Mode::Field { key, .. } if key == "action"));
    e.paste("proxy:");
    press(&mut e, KeyCode::Enter);
    assert!(matches!(&e.form.mode, Mode::Field { key, error: Some(_), .. } if key == "action"));
    e.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))
        .unwrap();
    e.paste("edge");
    press(&mut e, KeyCode::Enter);
    let saved: astra_model::config::routing::RoutingConfig =
        toml::from_str(&e.prepare_save().unwrap()).unwrap();
    saved.validate_structure().unwrap();
    assert_eq!(saved.rules[0].kind, "process_path");
    assert_eq!(saved.rules[0].value, "C:/Apps/Test App/program.exe");
    assert_eq!(saved.rules[0].action, "proxy:edge");
    assert_eq!(saved.rules[1].value, "example.com");
    assert_eq!(saved.rules[2].value, "CN");
}

#[test]
fn adding_from_a_collapsed_rule_group_inserts_before_its_first_rule() {
    let mut e = rules();
    e.form.expanded_rule_groups.clear();
    e.form.selected = e
        .visible_rows(&e.document().unwrap())
        .iter()
        .position(|row| matches!(row, FlatRow::RuleGroup { start: 1, .. }))
        .unwrap();
    press(&mut e, KeyCode::Char('n'));
    assert!(matches!(&e.form.mode, Mode::Field { key, .. } if key == "kind"));
    press(&mut e, KeyCode::Enter);
    e.paste("before-geoip.test");
    press(&mut e, KeyCode::Enter);
    press(&mut e, KeyCode::Enter);
    let saved: astra_model::config::routing::RoutingConfig =
        toml::from_str(&e.prepare_save().unwrap()).unwrap();
    let values: Vec<_> = saved.rules.iter().map(|rule| rule.value.as_str()).collect();
    assert_eq!(values, ["example.com", "before-geoip.test", "CN"]);
}

#[test]
fn moving_rules_to_the_ends_preserves_order_focus_and_noop_history() {
    let mut e = Editor::new_routing("rules".into(), "default_action='block'\nrules=[{kind='port',value='1',action='block'},{kind='port',value='2',action='block'},{kind='port',value='3',action='block'},{kind='port',value='4',action='block'}]\n".into());
    let order = |e: &Editor| {
        let saved: astra_model::config::routing::RoutingConfig = toml::from_str(&e.text()).unwrap();
        saved.rules.into_iter().map(|r| r.value).collect::<Vec<_>>()
    };
    let first = KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL);
    let last = KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL);
    e.focus_item(&e.document().unwrap(), "rules", 0);
    let original = e.text();
    e.key(first).unwrap();
    assert_eq!(e.text(), original);
    assert!(e.history.is_empty());
    press(&mut e, KeyCode::Char('v'));
    e.focus_item(&e.document().unwrap(), "rules", 2);
    press(&mut e, KeyCode::Char('v'));
    e.key(first).unwrap();
    assert_eq!(order(&e), ["1", "3", "2", "4"]);
    assert_eq!(e.selected_rule_index().unwrap(), 1);
    assert_eq!(e.form.marked_rules, [0, 1]);
    e.key(last).unwrap();
    assert_eq!(order(&e), ["2", "4", "1", "3"]);
    assert_eq!(e.form.marked_rules, [2, 3]);
    let edits = e.history.len();
    e.key(last).unwrap();
    assert_eq!(e.history.len(), edits);
    e.restore(false).unwrap();
    e.restore(false).unwrap();
    assert_eq!(e.text(), original);
    e.focus_item(&e.document().unwrap(), "rules", 0);
    e.key(last).unwrap();
    assert_eq!(order(&e), ["2", "3", "4", "1"]);
    assert!(e.form.marked_rules.is_empty());
}

#[test]
fn rule_add_edit_reorder_and_confirm_delete_keep_matching_order() {
    let mut e = rules();
    let doc = e.document().unwrap();
    e.form.selected = e
        .visible_rows(&doc)
        .iter()
        .position(
            |r| matches!(r, FlatRow::Collection { path, .. } if last_key(path) == Some("rules")),
        )
        .unwrap();
    press(&mut e, KeyCode::Char('n'));
    // A new rule opens its fields one after another; stop and edit them directly.
    assert!(matches!(&e.form.mode, Mode::Field { key, .. } if key == "kind"));
    press(&mut e, KeyCode::Esc);
    field(&mut e, "value", "new.example");
    field(&mut e, "action", "proxy:edge");
    press(&mut e, KeyCode::Esc);
    assert!(matches!(
        e.visible_rows(&e.document().unwrap()).get(e.form.selected),
        Some(FlatRow::Rule { index: 2, .. })
    ));
    press(&mut e, KeyCode::Char('K'));
    let doc = e.document().unwrap();
    let a = doc["rules"].as_array_of_tables().unwrap();
    assert_eq!(a.get(1).unwrap()["value"].as_str(), Some("new.example"));
    let before = e.text();
    press(&mut e, KeyCode::Char('d'));
    assert_ne!(e.text(), before);
    press(&mut e, KeyCode::Char('u'));
    assert_eq!(e.text(), before);
    e.key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(
        e.document().unwrap()["rules"]
            .as_array_of_tables()
            .unwrap()
            .len(),
        2
    );
}
#[test]
fn new_outbound_wizard_and_protocol_switch_use_valid_field_shapes() {
    let mut e = Editor::new("proxy".into(), "socks5_listen = '127.0.0.1:1080'\n".into());
    e.form.path = path(&["outbounds"]);
    press(&mut e, KeyCode::Char('n'));
    press(&mut e, KeyCode::Down);
    press(&mut e, KeyCode::Down);
    press(&mut e, KeyCode::Enter);
    assert_eq!(
        e.document().unwrap()["outbounds"][0]["kind"].as_str(),
        Some("native")
    );
    assert!(matches!(&e.form.mode, Mode::Field { key, .. } if key == "tag"));
    press(&mut e, KeyCode::Esc);
    e.form.path.push(Part::Key("config".into()));
    field(&mut e, "server", "my.node.example");
    field(&mut e, "protocol", "tuic");
    let doc = e.document().unwrap();
    let config = table_at(doc.as_table(), &e.form.path).unwrap();
    assert_eq!(
        config.get("server").unwrap().as_str(),
        Some("my.node.example")
    );
    assert_eq!(config.get("protocol").unwrap().as_str(), Some("tuic"));
    assert!(config.get("password").is_some());
    field(&mut e, "tuic_idle_timeout_secs", "30");
    field(&mut e, "protocol", "vless");
    let doc = e.document().unwrap();
    assert!(table_at(doc.as_table(), &e.form.path)
        .unwrap()
        .get("tuic_idle_timeout_secs")
        .is_none());
}
#[test]
fn nested_tls_transport_headers_and_inline_tables_are_editable() {
    let mut e = native();
    e.form.path = node_path();
    e.form.path.extend(path(&["config", "tls"]));
    field(&mut e, "ca_file", "private CA.pem");
    e.form.path = node_path();
    e.form
        .path
        .extend(path(&["config", "transport", "headers"]));
    let doc = e.document().unwrap();
    e.form.selected = e
        .visible_rows(&doc)
        .iter()
        .position(|r| matches!(r,FlatRow::AddHeader{path} if path == &e.form.path))
        .unwrap();
    press(&mut e, KeyCode::Enter);
    e.paste("X-Custom");
    press(&mut e, KeyCode::Enter);
    e.paste("中文 header");
    press(&mut e, KeyCode::Enter);
    let doc = e.document().unwrap();
    assert_eq!(
        table_at(doc.as_table(), &e.form.path)
            .unwrap()
            .get("X-Custom")
            .unwrap()
            .as_str(),
        Some("中文 header")
    );
    assert!(e.text().contains("private CA.pem"));
    let mut inline = Editor::new_routing("rules".into(), "default_action = 'direct'\nrules = [{ kind = 'domain_exact', value = 'a.example', action = 'block' }]\n".into());
    inline.form.path = vec![Part::Key("rules".into()), Part::Index(0)];
    field(&mut inline, "value", "b.example");
    assert_eq!(
        inline.document().unwrap()["rules"][0]["value"].as_str(),
        Some("b.example")
    );
}
#[test]
fn process_rules_and_local_default_are_editable_without_losing_rule_order() {
    let mut e = Editor::new_routing("rules".into(), "default_action='proxy:edge'\n[[rules]]\nkind='domain_suffix'\nvalue='example.com'\naction='block'\n".into());
    e.form.path = vec![];
    field(&mut e, "direct_local", "false");
    e.form.path = vec![Part::Key("rules".into()), Part::Index(0)];
    field(&mut e, "kind", "process_name");
    field(&mut e, "value", "browser.exe");
    assert_eq!(
        e.document().unwrap()["rules"][0]["kind"].as_str(),
        Some("process_name")
    );
    field(&mut e, "kind", "process_path");
    field(&mut e, "value", "C:/Apps/browser.exe");
    assert_eq!(
        e.document().unwrap()["rules"][0]["value"].as_str(),
        Some("C:/Apps/browser.exe")
    );
    assert_eq!(e.document().unwrap()["direct_local"].as_bool(), Some(false));
}
#[test]
fn geoip_and_named_rule_sets_can_be_created_and_edited() {
    let mut e = Editor::new_routing("rules".into(), "default_action='direct'\n".into());
    e.form.path = vec![];
    field(&mut e, "geoip_database", "Country.mmdb");
    field(&mut e, "geosite_database", "geosite.dat");
    let doc = e.document().unwrap();
    e.form.selected = e
        .visible_rows(&doc)
        .iter()
        .position(
            |row| matches!(row,FlatRow::Section{path,..} if last_key(path)==Some("rule_sets")),
        )
        .unwrap();
    press(&mut e, KeyCode::Char('n'));
    e.paste("ads");
    press(&mut e, KeyCode::Enter);
    field(&mut e, "payload", "['+.ads.test']");
    let doc = e.document().unwrap();
    assert_eq!(doc["rule_sets"]["ads"]["behavior"].as_str(), Some("domain"));
    assert_eq!(
        doc["rule_sets"]["ads"]["payload"]
            .as_array()
            .unwrap()
            .get(0)
            .unwrap()
            .as_str(),
        Some("+.ads.test")
    );
    assert_eq!(doc["geoip_database"].as_str(), Some("Country.mmdb"));
}
#[test]
fn moving_native_nodes_keeps_each_nested_configuration_with_its_node() {
    let mut e = Editor::new("proxy".into(), "socks5_listen = '127.0.0.1:1080'\n".into());
    let mut doc = e.document().unwrap();
    let mut array = ArrayOfTables::new();
    for (tag, server) in [("first", "first.example"), ("second", "second.example")] {
        let mut t = outbound_template("native:vless", tag);
        t["config"]["server"] = value(server);
        t["config"]["tls"]["server_name"] = value(server);
        array.push(t);
    }
    doc["outbounds"] = Item::ArrayOfTables(array);
    e.update(doc);
    e.form.path = path(&["outbounds"]);
    let doc = e.document().unwrap();
    e.focus_item(&doc, "outbounds", 1);
    press(&mut e, KeyCode::Char('K'));
    let doc = e.document().unwrap();
    assert_eq!(doc["outbounds"][0]["tag"].as_str(), Some("second"));
    assert_eq!(
        doc["outbounds"][0]["config"]["server"].as_str(),
        Some("second.example")
    );
    assert_eq!(
        doc["outbounds"][0]["config"]["tls"]["server_name"].as_str(),
        Some("second.example")
    );
    assert_eq!(
        doc["outbounds"][1]["config"]["server"].as_str(),
        Some("first.example")
    );
}
#[test]
fn optional_fields_delete_and_required_fields_remain_protected() {
    let mut e = native();
    e.form.path = node_path();
    e.form.path.extend(path(&["config"]));
    let doc = e.document().unwrap();
    let config_path = e.form.path.clone();
    e.focus_field(&doc, &config_path, "port");
    assert!(e.key(key(KeyCode::Char('d'))).is_err());
    let mut tls_path = config_path;
    tls_path.push(Part::Key("tls".into()));
    e.form.selected = e
        .visible_rows(&doc)
        .iter()
        .position(|r| matches!(r,FlatRow::Section{path,..} if path == &tls_path))
        .unwrap();
    press(&mut e, KeyCode::Char('d'));
    assert!(table_at(e.document().unwrap().as_table(), &e.form.path)
        .unwrap()
        .get("tls")
        .is_none());
}
#[test]
fn rule_categories_fold_with_arrows_without_changing_configuration() {
    let mut e = rules();
    let original = e.text();
    let doc = e.document().unwrap();
    assert!(e
        .visible_rows(&doc)
        .iter()
        .any(|r| matches!(r, FlatRow::Rule { .. })));
    let rows = e.visible_rows(&doc);
    e.form.selected = rows
        .iter()
        .position(|row| matches!(row, FlatRow::RuleGroup { .. }))
        .unwrap();
    press(&mut e, KeyCode::Left);
    let rows = e.visible_rows(&doc);
    assert!(!rows.iter().any(|r| matches!(r, FlatRow::Rule { index: 0, .. })));
    e.form.selected = rows
        .iter()
        .position(
            |row| matches!(row,FlatRow::Collection {path,..} if last_key(path)==Some("rules")),
        )
        .unwrap();
    press(&mut e, KeyCode::Left);
    let rows = e.visible_rows(&doc);
    assert!(!rows.iter().any(|r| matches!(r, FlatRow::Rule { .. } | FlatRow::RuleGroup { .. })));
    press(&mut e, KeyCode::Right);
    assert!(e
        .visible_rows(&doc)
        .iter()
        .any(|row| matches!(row, FlatRow::RuleGroup { .. })));
    let group_rows = e.visible_rows(&doc);
    e.form.selected = group_rows
        .iter()
        .position(|row| matches!(row, FlatRow::RuleGroup { .. }))
        .unwrap();
    press(&mut e, KeyCode::Right);
    let rows = e.visible_rows(&doc);
    for index in 0..2 {
        for key in ["kind", "value", "action"] {
            assert!(rows.iter().any(|r| matches!(r, FlatRow::Field { path, spec, .. } if path == &vec![Part::Key("rules".into()), Part::Index(index)] && spec.key == key)));
        }
    }
    let indexes: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            if let FlatRow::Rule { index, .. } = row {
                Some(*index)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        indexes,
        (0..doc["rules"].as_array_of_tables().unwrap().len()).collect::<Vec<_>>()
    );
    press(&mut e, KeyCode::End);
    assert_eq!(e.form.selected, rows.len() - 1);
    press(&mut e, KeyCode::Home);
    assert_eq!(e.form.selected, 0);
    assert_eq!(e.text(), original);
    assert!(!e.can_close());
}
#[test]
fn arrow_navigation_folds_rule_groups_without_capturing_field_text() {
    let mut e = Editor::new_routing("rules".into(), "default_action='direct'\nrules=[{kind='domain_exact',value='first.test',action='block'},{kind='ip_cidr',value='10.0.0.0/8',action='direct'},{kind='domain_exact',value='last.test',action='block'}]".into());
    let original = e.text();
    let doc = e.document().unwrap();
    let groups = rule_groups(doc["rules"].as_array_of_tables().unwrap());
    assert_eq!(
        groups.iter().map(|v| v.0).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    e.form.selected = 0;
    let row_count = e.visible_rows(&doc).len();
    assert!(row_count >= 2);
    press(&mut e, KeyCode::Char('j'));
    assert_eq!(e.form.selected, 1);
    press(&mut e, KeyCode::Char('k'));
    assert_eq!(e.form.selected, 0);
    press(&mut e, KeyCode::Char('G'));
    assert_eq!(e.form.selected, row_count - 1);
    press(&mut e, KeyCode::Char('g'));
    press(&mut e, KeyCode::Char('g'));
    assert_eq!(e.form.selected, 0);
    e.focus_field(&doc, &[], "default_action");
    press(&mut e, KeyCode::Enter);
    for ch in "hjklgg:".chars() {
        press(&mut e, KeyCode::Char(ch));
    }
    assert!(matches!(&e.form.mode, Mode::Field { input, .. } if input.text == "hjklgg:"));
    press(&mut e, KeyCode::Esc);
    assert_eq!(e.text(), original);
    e.focus_field(&doc, &[Part::Key("rules".into()), Part::Index(1)], "value");
    press(&mut e, KeyCode::Left);
    assert!(matches!(
        e.visible_rows(&doc).get(e.form.selected),
        Some(FlatRow::RuleGroup { start: 1, .. })
    ));
    press(&mut e, KeyCode::Left);
    assert!(matches!(
        e.visible_rows(&doc).get(e.form.selected),
        Some(FlatRow::Collection { .. })
    ));
    assert_eq!(e.text(), original);
}
#[test]
fn escape_leaves_rule_fields_then_group_without_changing_rule_order() {
    let mut editor = Editor::new_routing("rules".into(), "default_action='direct'\nrules=[{kind='domain_exact',value='first.test',action='block'},{kind='ip_cidr',value='10.0.0.0/8',action='direct'}]".into());
    let original = editor.text();
    let doc = editor.document().unwrap();
    editor.focus_field(&doc, &[Part::Key("rules".into()), Part::Index(1)], "value");
    press(&mut editor, KeyCode::Esc);
    assert!(matches!(
        editor.visible_rows(&doc).get(editor.form.selected),
        Some(FlatRow::Rule { index: 1, .. })
    ));
    press(&mut editor, KeyCode::Esc);
    assert!(matches!(
        editor.visible_rows(&doc).get(editor.form.selected),
        Some(FlatRow::RuleGroup { start: 1, .. })
    ));
    press(&mut editor, KeyCode::Esc);
    assert!(matches!(
        editor.visible_rows(&doc).get(editor.form.selected),
        Some(FlatRow::Collection { .. })
    ));
    assert!(!editor.can_close());
    assert_eq!(editor.text(), original);
}
#[test]
fn only_nodes_fold_and_their_nested_fields_share_the_same_page() {
    let mut e = native();
    let doc = e.document().unwrap();
    let original = e.text();
    assert!(!e
        .visible_rows(&doc)
        .iter()
        .any(|r| matches!(r,FlatRow::Field{path,..} if node_index(path).is_some())));
    e.focus_item(&doc, "outbounds", 0);
    press(&mut e, KeyCode::Enter);
    let rows = e.visible_rows(&doc);
    for (suffix, key) in [
        (vec!["config"], "protocol"),
        (vec!["config", "tls"], "server_name"),
        (vec!["config", "transport"], "kind"),
    ] {
        let mut full_path = node_path();
        full_path.extend(path(&suffix));
        assert!(rows.iter().any(
            |r| matches!(r,FlatRow::Field{path,spec,..} if path == &full_path && spec.key == key)
        ));
    }
    assert!(rows.iter().any(|r| matches!(r, FlatRow::AddHeader { .. })));
    e.form.selected = rows
        .iter()
        .position(|r| matches!(r,FlatRow::Section{path,..} if last_key(path) == Some("transport")))
        .unwrap();
    press(&mut e, KeyCode::Enter);
    assert_eq!(e.visible_rows(&doc).len(), rows.len());
    assert!(e.can_close());
    press(&mut e, KeyCode::Left);
    assert!(e.can_close());
    assert!(!e
        .visible_rows(&doc)
        .iter()
        .any(|r| matches!(r,FlatRow::Field{path,..} if node_index(path).is_some())));
    assert_eq!(e.text(), original);
}
#[test]
fn node_fold_state_follows_reordering_and_deletion() {
    let mut e = native();
    let mut doc = e.document().unwrap();
    doc["outbounds"]
        .as_array_of_tables_mut()
        .unwrap()
        .push(outbound_template("socks5", "second"));
    e.update(doc);
    let doc = e.document().unwrap();
    e.focus_item(&doc, "outbounds", 0);
    press(&mut e, KeyCode::Enter);
    press(&mut e, KeyCode::Char('J'));
    assert_eq!(e.form.expanded_nodes, vec![1]);
    let doc = e.document().unwrap();
    assert_eq!(doc["outbounds"][1]["tag"].as_str(), Some("edge"));
    e.focus_item(&doc, "outbounds", 0);
    press(&mut e, KeyCode::Char('d'));
    assert_eq!(e.form.expanded_nodes, vec![0]);
    let mut restored = e.clone();
    restored.normalize();
    assert_eq!(restored.form.expanded_nodes, vec![0]);
    assert_eq!(
        restored.document().unwrap()["outbounds"][0]["tag"].as_str(),
        Some("edge")
    );
}
#[test]
fn tls_switch_is_inline_and_editing_a_disabled_tls_field_sets_a_valid_server_name() {
    let mut e = native();
    let doc = e.document().unwrap();
    e.expand_node(0);
    e.form.selected = e
        .visible_rows(&doc)
        .iter()
        .position(|r| matches!(r,FlatRow::Section{path,..} if last_key(path) == Some("tls")))
        .unwrap();
    press(&mut e, KeyCode::Enter);
    assert!(e.document().unwrap()["outbounds"][0]["config"]
        .get("tls")
        .is_none());
    e.form.path = node_path();
    e.form.path.extend(path(&["config", "tls"]));
    field(&mut e, "ca_file", "new CA.pem");
    let doc = e.document().unwrap();
    assert_eq!(
        doc["outbounds"][0]["config"]["tls"]["server_name"].as_str(),
        Some("your.server.example")
    );
    assert_eq!(
        doc["outbounds"][0]["config"]["tls"]["ca_file"].as_str(),
        Some("new CA.pem")
    );
}

#[cfg(test)]
mod text_input_history_tests {
    use super::*;
    use crate::kit::TextInput;
    #[test]
    fn unicode_field_editing_undo_redo_preserves_cursor_and_legacy_serialization() {
        let mut input = TextInput::new("a界c".into());
        input.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        input.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(input.text, "ac");
        input.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(input.text, "a界c");
        assert_eq!(input.cursor, 2);
        input.key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));
        assert_eq!(input.text, "ac");
        assert_eq!(input.cursor, 1);
        let old: TextInput =
            serde_json::from_str(r#"{"text":"legacy","cursor":6,"replace":false}"#).unwrap();
        assert!(old.undo.is_empty());
        assert!(old.redo.is_empty());
    }
}

#[test]
fn server_editor_exposes_listeners_and_users_without_inserting_rules() {
    let source = "[[listeners]]\ntag='edge'\nprotocol='vless'\nlisten='0.0.0.0:443'\n[[listeners.users]]\nname='alice'\nuuid='00000000-0000-0000-0000-000000000001'\n";
    let mut editor = Editor::new("srv".into(), source.into()).with_kind(CoreKind::Server);
    editor.interfaces = vec!["en0".into()];
    let doc = editor.document().unwrap();
    let rows = editor.visible_rows(&doc);
    assert!(rows
        .iter()
        .any(|row| matches!(row, FlatRow::Section { label, .. } if label.contains("#1 edge"))));
    assert!(rows
        .iter()
        .any(|row| matches!(row, FlatRow::Section { label, .. } if label.contains("#1 alice"))));

    editor.new_entry().unwrap();
    let doc = editor.document().unwrap();
    assert!(doc.get("rules").is_none());
    assert_eq!(
        collection(&doc, &[Part::Key("listeners".into())])
            .unwrap()
            .len(),
        2
    );

    let rows = editor.visible_rows(&doc);
    let users_row = rows
        .iter()
        .position(|r| matches!(r, FlatRow::Collection { path, .. } if path == &[Part::Key("listeners".into()), Part::Index(0), Part::Key("users".into())]))
        .unwrap();
    editor.form.selected = users_row;
    editor.new_entry().unwrap();
    let doc = editor.document().unwrap();
    assert_eq!(
        collection(
            &doc,
            &[
                Part::Key("listeners".into()),
                Part::Index(0),
                Part::Key("users".into())
            ]
        )
        .unwrap()
        .len(),
        2
    );

    let rows = editor.visible_rows(&doc);
    let second_listener = rows
        .iter()
        .position(|r| matches!(r, FlatRow::Section { path, .. } if path == &[Part::Key("listeners".into()), Part::Index(1)]))
        .unwrap();
    editor.form.selected = second_listener;
    editor.delete_selected().unwrap();
    let doc = editor.document().unwrap();
    assert_eq!(
        collection(&doc, &[Part::Key("listeners".into())])
            .unwrap()
            .len(),
        1
    );

    let text = editor.text();
    editor.import(text).unwrap();
    assert_eq!(editor.interfaces, vec!["en0".to_owned()]);
}

#[test]
fn vim_navigation_and_fold_chords_work_without_conflicting_with_inputs() {
    let mut e = Editor::new_routing(
        "rules".into(),
        "default_action='direct'\nrules=[{kind='domain_exact',value='first.test',action='block'},{kind='ip_cidr',value='10.0.0.0/8',action='direct'},{kind='domain_exact',value='last.test',action='block'}]".into(),
    );
    let doc = e.document().unwrap();

    // zM folds everything and moves selection to the top; zR expands everything.
    press(&mut e, KeyCode::Char('z'));
    assert!(e.form.vim_z);
    press(&mut e, KeyCode::Char('R'));
    assert!(!e.form.vim_z);
    let expanded_rows = e.visible_rows(&doc).len();

    press(&mut e, KeyCode::Char('z'));
    press(&mut e, KeyCode::Char('M'));
    let collapsed_rows = e.visible_rows(&doc).len();
    assert!(collapsed_rows < expanded_rows);
    assert_eq!(e.form.selected, 0);

    // Move to the `rules` collection and test zo / zc and l / h folding.
    let rules_row = e
        .visible_rows(&doc)
        .iter()
        .position(|r| matches!(r, FlatRow::Collection { .. }))
        .unwrap();
    e.form.selected = rules_row;
    press(&mut e, KeyCode::Char('z'));
    press(&mut e, KeyCode::Char('o'));
    assert!(e.visible_rows(&doc).len() > collapsed_rows);

    press(&mut e, KeyCode::Char('z'));
    press(&mut e, KeyCode::Char('c'));
    assert_eq!(e.visible_rows(&doc).len(), collapsed_rows);

    press(&mut e, KeyCode::Char('l'));
    assert!(e.visible_rows(&doc).len() > collapsed_rows);
    press(&mut e, KeyCode::Char('h'));
    assert_eq!(e.visible_rows(&doc).len(), collapsed_rows);

    // Expand all again, then verify G, Ctrl-u, Ctrl-d, gg, j, k.
    press(&mut e, KeyCode::Char('z'));
    press(&mut e, KeyCode::Char('R'));
    let total = e.visible_rows(&doc).len();
    assert!(total > 3);

    press(&mut e, KeyCode::Char('G'));
    assert_eq!(e.form.selected, total - 1);
    e.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(e.form.selected < total - 1);
    e.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(e.form.selected > 0);

    press(&mut e, KeyCode::Char('g'));
    assert!(e.form.vim_g);
    press(&mut e, KeyCode::Char('g'));
    assert!(!e.form.vim_g);
    assert_eq!(e.form.selected, 0);

    press(&mut e, KeyCode::Char('j'));
    assert_eq!(e.form.selected, 1);
    press(&mut e, KeyCode::Char('k'));
    assert_eq!(e.form.selected, 0);

    // Entering Mode::Field preserves chord letters, :, and Ctrl-u clear-input.
    e.focus_field(&doc, &[], "default_action");
    press(&mut e, KeyCode::Enter);
    for ch in "zcrMgg:".chars() {
        press(&mut e, KeyCode::Char(ch));
    }
    assert!(matches!(&e.form.mode, Mode::Field { input, .. } if input.text == "zcrMgg:"));
    e.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(matches!(&e.form.mode, Mode::Field { input, .. } if input.text.is_empty()));
    press(&mut e, KeyCode::Esc);
}

#[test]
fn egress_schema_field_choices_and_display_field_value() {
    let mut e = Editor::new(
        "proxy".into(),
        "socks5_listen='127.0.0.1:1080'\n[process_bindings.'C:\\app.exe']\nkind='interface'\nname='eth0'\n[proxy_groups.custom]\nmembers=['DIRECT']\n"
            .into(),
    );
    let doc = e.document().unwrap();

    // `egress` sits right above `system_proxy` / `tun`.
    let root_groups: Vec<String> = e
        .schema_rows(&doc, &[])
        .into_iter()
        .filter_map(|r| match r {
            Row::Group { key, .. } => Some(key),
            _ => None,
        })
        .collect();
    let egress_idx = root_groups.iter().position(|k| k == "egress").unwrap();
    if let Some(sys_idx) = root_groups.iter().position(|k| k == "system_proxy") {
        assert_eq!(egress_idx + 1, sys_idx);
    }

    // `tun` no longer exposes legacy gateway/interface keys and has default split routes.
    let tun_fields: Vec<Spec> = e
        .schema_rows(&doc, &path(&["tun"]))
        .into_iter()
        .filter_map(|r| match r {
            Row::Field(s) => Some(s),
            _ => None,
        })
        .collect();
    for removed in ["auto_gateway", "gateway", "gateway6", "interface"] {
        assert!(
            !tun_fields.iter().any(|s| s.key == removed),
            "tun must not expose {removed}"
        );
    }
    let routes_spec = tun_fields.iter().find(|s| s.key == "routes").unwrap();
    assert_eq!(routes_spec.default, "[\"0.0.0.0/1\", \"128.0.0.0/1\"]");

    // `egress` exposes interface, gateway, gateway6 with default "auto".
    let egress_fields: Vec<Spec> = e
        .schema_rows(&doc, &path(&["egress"]))
        .into_iter()
        .filter_map(|r| match r {
            Row::Field(s) => Some(s),
            _ => None,
        })
        .collect();
    assert_eq!(
        egress_fields
            .iter()
            .map(|s| (s.key.as_str(), s.default.as_str()))
            .collect::<Vec<_>>(),
        [("interface", "auto"), ("gateway", "auto"), ("gateway6", "auto")]
    );

    // field_choices for egress.interface, egress.gateway, egress.gateway6, proxy_groups.*.interface, process_bindings.*.name.
    e.interfaces = vec!["CustomNic".into()];
    e.form.path = path(&["egress"]);
    let iface_choices = e
        .field_choices(&doc, "interface", &TextInput::new(String::new()))
        .unwrap();
    assert_eq!(iface_choices[0].value, "auto");
    assert_eq!(iface_choices[1].value, "system");
    assert!(iface_choices.iter().any(|c| c.value == "CustomNic"));
    assert_eq!(
        e.suggestions(&doc, "interface", &TextInput::new(String::new()))
            .unwrap(),
        iface_choices.iter().map(|c| c.value.clone()).collect::<Vec<_>>()
    );

    // Case-insensitive filtering matches both value and label, preserving order.
    let mut filter = TextInput::new("CUSTOMNIC".into());
    filter.replace = false;
    let filtered = e.field_choices(&doc, "interface", &filter).unwrap();
    assert_eq!(
        filtered.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(),
        ["CustomNic"]
    );
    let mut label_filter = TextInput::new("跟随系统".into());
    label_filter.replace = false;
    crate::app::i18n::with_language(crate::app::i18n::Language::Simplified, || {
        let filtered = e.field_choices(&doc, "interface", &label_filter).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].value, "system");
    });

    for gw_key in ["gateway", "gateway6"] {
        let gw_choices = e
            .field_choices(&doc, gw_key, &TextInput::new(String::new()))
            .unwrap();
        assert_eq!(gw_choices[0].value, "auto");
        assert_eq!(gw_choices[1].value, "none");
    }

    e.form.path = path(&["proxy_groups", "custom"]);
    let group_choices = e
        .field_choices(&doc, "interface", &TextInput::new(String::new()))
        .unwrap();
    assert_eq!(group_choices[0].value, "");
    assert_eq!(group_choices[1].value, "auto");
    assert_eq!(group_choices[2].value, "system");
    assert!(group_choices.iter().any(|c| c.value == "CustomNic"));

    e.form.path = path(&["process_bindings", "C:\\app.exe"]);
    let binding_choices = e
        .field_choices(&doc, "name", &TextInput::new(String::new()))
        .unwrap();
    assert!(!binding_choices.iter().any(|c| c.value == "auto" || c.value.is_empty()));
    assert!(binding_choices.iter().any(|c| c.value == "CustomNic"));

    // display_field_value formatting.
    crate::app::i18n::with_language(crate::app::i18n::Language::English, || {
        assert_eq!(
            e.display_field_value(&path(&["egress"]), "interface", "auto"),
            "Auto-detect"
        );
        assert_eq!(
            e.display_field_value(&path(&["egress"]), "interface", "system"),
            "Follow system route"
        );
        assert_eq!(
            e.display_field_value(&path(&["egress"]), "gateway", "none"),
            "No gateway (On-Link)"
        );
        assert_eq!(
            e.display_field_value(&path(&["proxy_groups", "custom"]), "interface", ""),
            "Inherit global egress"
        );
        assert_eq!(
            e.display_field_value(&path(&["proxy_groups", "custom"]), "interface", "inherit"),
            "Inherit global egress"
        );
    });

    // Committing "auto" on egress.* and "" on proxy_groups.*.interface.
    e.form.path = path(&["egress"]);
    field(&mut e, "interface", "CustomNic");
    field(&mut e, "interface", "auto");
    assert_eq!(e.document().unwrap()["egress"]["interface"].as_str(), Some("auto"));
    field(&mut e, "gateway", "192.168.1.1");
    assert_eq!(
        e.document().unwrap()["egress"]["gateway"].as_str(),
        Some("192.168.1.1")
    );
    open_field(&mut e, "gateway");
    e.paste("not-an-ip");
    assert!(e.commit_field().is_err());
    press(&mut e, KeyCode::Esc);

    open_field(&mut e, "gateway6");
    e.paste("not-ipv6");
    assert!(e.commit_field().is_err());
    press(&mut e, KeyCode::Esc);
    field(&mut e, "gateway6", "none");
    assert_eq!(
        e.document().unwrap()["egress"]["gateway6"].as_str(),
        Some("none")
    );

    e.form.path = path(&["proxy_groups", "custom"]);
    field(&mut e, "interface", "auto");
    assert_eq!(
        e.document().unwrap()["proxy_groups"]["custom"]["interface"].as_str(),
        Some("auto")
    );
    field(&mut e, "interface", "");
    assert!(e.document().unwrap()["proxy_groups"]["custom"]
        .get("interface")
        .is_none());
}

#[test]
fn nodes_scope_edits_outbounds_checks_other_tags_and_uses_dialer_union() {
    let mut nodes = Editor::new_nodes(
        "proxy".into(),
        "[[outbounds]]\ntag='hk'\nkind='socks5'\nserver='127.0.0.1:1080'\n".into(),
    )
    .with_new_file(true);
    assert_eq!(nodes.scope, EditorScope::Nodes);
    assert_eq!(nodes.original_for_save(), None);
    nodes.set_original(nodes.text());
    assert_eq!(nodes.original_for_save(), Some(nodes.text()));

    nodes.set_other_node_tags(vec!["jp-ext".into()]);
    nodes.set_node_tags(vec!["hk".into(), "jp-ext".into()]);

    // Adding an outbound uses Mode::NewOutbound in Nodes scope.
    nodes.new_entry().unwrap();
    assert!(matches!(nodes.form.mode, Mode::NewOutbound(_)));
    press(&mut nodes, KeyCode::Esc);

    // Duplicate tag check catches tags defined in other .nodes.toml sources.
    nodes.form.path = vec![Part::Key("outbounds".into()), Part::Index(0)];
    open_field(&mut nodes, "tag");
    nodes.paste("jp-ext");
    assert!(nodes.commit_field().is_err());
    press(&mut nodes, KeyCode::Esc);

    // dialer_proxy choices expose merged node tags across sources + own nodes.
    let doc = nodes.document().unwrap();
    let choices = nodes
        .field_choices(&doc, "dialer_proxy", &crate::kit::TextInput::default())
        .unwrap();
    assert!(choices.iter().any(|c| c.value == "jp-ext"), "{choices:?}");

    // Non-outbounds root keys are rejected in Nodes scope.
    assert!(nodes.import("socks5_listen='127.0.0.1:1080'\n".into()).is_err());
}

#[test]
fn config_scope_exposes_node_files_and_split_inline_nodes_action() {
    let inline = "socks5_listen='127.0.0.1:1080'\nnode_files=['nodes/hk.nodes.toml']\n[[outbounds]]\ntag='legacy-1'\nkind='socks5'\nserver='127.0.0.1:2080'\n";
    let mut cfg = Editor::new("proxy".into(), inline.into()).with_kind(CoreKind::Core);
    assert!(cfg.has_inline_outbounds());
    let doc = cfg.document().unwrap();
    let rows = cfg.visible_rows(&doc);
    assert!(rows.iter().any(|r| matches!(r, FlatRow::SplitInlineNodes)));
    assert!(rows
        .iter()
        .any(|r| matches!(r, FlatRow::Field { spec, .. } if spec.key == "node_files")));

    let split_row = rows
        .iter()
        .position(|r| matches!(r, FlatRow::SplitInlineNodes))
        .unwrap();
    cfg.form.selected = split_row;
    assert!(cfg.requests_split_inline_nodes(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));

    let (core_toml, nodes_toml) = cfg
        .split_inline_nodes(Some(
            "[[outbounds]]\ntag='existing'\nkind='direct'\n",
        ))
        .unwrap();
    assert!(!core_toml.contains("legacy-1"));
    assert!(core_toml.contains("node_files"));
    assert!(nodes_toml.contains("legacy-1"));
    assert!(nodes_toml.contains("existing"));

    // Once outbounds are absent, Config root omits SplitInlineNodes and legacy outbounds row.
    let clean = Editor::new("proxy".into(), core_toml).with_kind(CoreKind::Core);
    assert!(!clean.has_inline_outbounds());
    let clean_doc = clean.document().unwrap();
    let clean_rows = clean.visible_rows(&clean_doc);
    assert!(!clean_rows.iter().any(|r| matches!(r, FlatRow::SplitInlineNodes)));
}

#[test]
fn nodes_scope_edits_subscription_and_proxy_groups_and_config_surfaces_migrate_action() {
    // 1. EditorScope::Nodes allows creating/editing [subscription] and [proxy_groups],
    // exposes UpdateSubscriptions, and unites other_node_tags in group member picker.
    let nodes_src = "\
[[outbounds]]
tag = 'local-node'
kind = 'socks5'
server = '127.0.0.1:1080'

[proxy_groups.PROXY]
members = ['local-node']
";
    let mut nodes = Editor::new_nodes("proxy".into(), nodes_src.into());
    nodes.other_node_tags = vec!["other-file-node".into()];

    let doc = nodes.document().unwrap();
    let rows = nodes.visible_rows(&doc);
    let sub_section_idx = rows
        .iter()
        .position(|r| matches!(r, FlatRow::Section { path, .. } if path == &vec![Part::Key("subscription".into())]))
        .expect("subscription section header");
    assert!(rows.iter().any(|r| {
        matches!(r, FlatRow::Section { path, .. } if path == &vec![Part::Key("proxy_groups".into())])
    }));

    // Navigate to [subscription] section header and press `n` -> creates [subscription] and opens url field.
    nodes.form.selected = sub_section_idx;
    nodes.new_entry().unwrap();
    assert!(nodes.text().contains("[subscription]"));
    nodes.paste("https://example.com/node-sub");
    nodes.commit_field().unwrap();
    let doc = nodes.document().unwrap();
    let rows = nodes.visible_rows(&doc);
    assert!(rows.iter().any(|r| matches!(r, FlatRow::UpdateSubscriptions)));
    let update_idx = rows
        .iter()
        .position(|r| matches!(r, FlatRow::UpdateSubscriptions))
        .unwrap();
    nodes.form.selected = update_idx;
    assert!(nodes.requests_subscription_update(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));

    // Member choices inside Nodes [proxy_groups.PROXY] unite local-node and other_node_tags.
    let pg_idx = rows
        .iter()
        .position(|r| matches!(r, FlatRow::Section { path, .. } if path == &vec![Part::Key("proxy_groups".into())]))
        .unwrap();
    nodes.form.selected = pg_idx;
    nodes.enter(true).unwrap();
    let pg_doc = nodes.document().unwrap();
    let pg_rows = nodes.visible_rows(&pg_doc);
    let proxy_idx = pg_rows
        .iter()
        .position(|r| matches!(r, FlatRow::Section { path, .. } if path == &vec![Part::Key("proxy_groups".into()), Part::Key("PROXY".into())]))
        .unwrap();
    nodes.form.selected = proxy_idx;
    nodes.enter(true).unwrap();
    let proxy_doc = nodes.document().unwrap();
    let proxy_rows = nodes.visible_rows(&proxy_doc);
    let members_row = proxy_rows
        .iter()
        .position(|r| matches!(r, FlatRow::Field { path, spec } if path == &vec![Part::Key("proxy_groups".into()), Part::Key("PROXY".into())] && spec.key == "members"))
        .unwrap();
    nodes.form.selected = members_row;
    nodes.enter(false).unwrap();
    match &nodes.form.mode {
        Mode::Members { options, .. } => {
            assert!(options.contains(&"local-node".to_string()));
            assert!(options.contains(&"other-file-node".to_string()));
        }
        _ => panic!("expected Mode::Members"),
    }
    press(&mut nodes, KeyCode::Esc);

    // 2. EditorScope::Config surfaces FlatRow::MigrateSubscriptions when [subscriptions] exists.
    let legacy_cfg = "\
socks5_listen = '127.0.0.1:1080'

[subscriptions.primary]
url = 'https://example.com/sub'
";
    let mut cfg = Editor::new("proxy".into(), legacy_cfg.into()).with_kind(CoreKind::Core);
    assert!(cfg.has_legacy_subscriptions());
    let cfg_doc = cfg.document().unwrap();
    let cfg_rows = cfg.visible_rows(&cfg_doc);
    assert!(cfg_rows.iter().any(|r| matches!(r, FlatRow::MigrateSubscriptions)));
    let mig_idx = cfg_rows
        .iter()
        .position(|r| matches!(r, FlatRow::MigrateSubscriptions))
        .unwrap();
    cfg.form.selected = mig_idx;
    assert!(cfg.requests_migrate_subscriptions(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
}
