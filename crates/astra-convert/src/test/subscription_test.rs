use astra_convert::{subscription::*, Options};

#[test]
fn subscriptions_become_groups_and_proxy_membership_is_controlled_on_each_group() {
    use astra_model::groups::{ensure_default, expand, validate, Group};
    use std::collections::{BTreeMap, HashSet};
    let mut doc: toml::Table = toml::from_str("[[outbounds]]\ntag='a'\nkind='socks5'\nserver='localhost:1'\n[[outbounds]]\ntag='b'\nkind='socks5'\nserver='localhost:2'\n[subscriptions.first]\nurl='https://example.com/a'\nmanaged_nodes=['a']\n[subscriptions.second]\nurl='https://example.com/b'\nmanaged_nodes=['b']\n").unwrap();
    prepare_groups(&mut doc).unwrap();
    assert_eq!(
        doc["proxy_groups"]["first"]["members"].as_array().unwrap(),
        &[toml::Value::String("a".into())]
    );
    assert_eq!(
        doc["proxy_groups"]["second"]["include_in_proxy"].as_bool(),
        Some(true)
    );
    doc["proxy_groups"]["first"]
        .as_table_mut()
        .unwrap()
        .insert("include_in_proxy".into(), false.into());
    doc["proxy_groups"]["first"]
        .as_table_mut()
        .unwrap()
        .insert("selected".into(), "a".into());
    prepare_groups(&mut doc).unwrap();
    let mut groups: BTreeMap<String, Group> = doc["proxy_groups"].clone().try_into().unwrap();
    let nodes: HashSet<_> = ["a", "b"].into_iter().map(str::to_owned).collect();
    ensure_default(&mut groups, &nodes).unwrap();
    let expanded = expand(&groups, &nodes).unwrap();
    assert_eq!(expanded["PROXY"].members, ["second"]);
    assert_eq!(expanded["first"].selected.as_deref(), Some("a"));
    validate(&groups, &nodes).unwrap();
    groups.get_mut("PROXY").unwrap().members = vec!["first".into(), "a".into()];
    assert_eq!(
        expand(&groups, &nodes).unwrap()["PROXY"].members,
        ["second"]
    );
}

#[test]
fn named_refresh_preserves_group_controls_and_other_subscription_members() {
    let current = "[subscriptions.first]\nurl='https://example.com/a'\n[subscriptions.second]\nurl='https://example.com/b'\n[proxy_groups.first]\nsubscription='first'\ninclude_in_proxy=false\nmode='auto'\n";
    let mut first = Subscription::default();
    let one = convert_nodes(&source("a"), &Options::default(), "test", false).unwrap();
    let two = convert_nodes(&source("b"), &Options::default(), "test", false).unwrap();
    let updated = merge_named(current, &one.core, &mut first, "first").unwrap();
    let mut second = Subscription::default();
    let updated = merge_named(&updated, &two.core, &mut second, "second").unwrap();
    let next = convert_nodes(&source("new-a"), &Options::default(), "test", false).unwrap();
    let updated = merge_named(&updated, &next.core, &mut first, "first").unwrap();
    let doc: toml::Value = toml::from_str(&updated).unwrap();
    assert_eq!(
        doc["proxy_groups"]["first"]["members"][0].as_str(),
        Some("new-a")
    );
    assert_eq!(
        doc["proxy_groups"]["first"]["include_in_proxy"].as_bool(),
        Some(false)
    );
    assert_eq!(doc["proxy_groups"]["first"]["mode"].as_str(), Some("auto"));
    assert_eq!(
        doc["proxy_groups"]["second"]["members"][0].as_str(),
        Some("b")
    );
    assert!(!doc["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["tag"].as_str() == Some("a")));
}

#[test]
fn named_refresh_changes_nodes_by_tag_and_leaves_identical_documents_intact() {
    let base = "[subscriptions.first]\nurl='https://example.com/a'\n[subscriptions.second]\nurl='https://example.com/b'\n";
    let outbounds = |nodes: &[(&str, u16)]| {
        nodes
            .iter()
            .map(|(tag, port)| {
                format!("[[outbounds]]\ntag='{tag}'\nkind='socks5'\nserver='localhost:{port}'\n")
            })
            .collect::<String>()
    };
    let first = outbounds(&[("keep", 1), ("remove", 2)]);
    let second = outbounds(&[("other", 3)]);
    let mut owned = Subscription::default();
    let initial = merge_named(base, &first, &mut owned, "first").unwrap();
    let mut other = Subscription::default();
    let initial = merge_named(&initial, &second, &mut other, "second").unwrap();
    assert_eq!(
        merge_named(&initial, &first, &mut owned, "first").unwrap(),
        initial
    );

    let next = outbounds(&[("keep", 4), ("new", 5)]);
    let updated = merge_named(&initial, &next, &mut owned, "first").unwrap();
    let doc: toml::Table = toml::from_str(&updated).unwrap();
    let nodes: Vec<_> = doc["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| {
            (
                value["tag"].as_str().unwrap(),
                value["server"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        nodes,
        [
            ("keep", "localhost:4"),
            ("other", "localhost:3"),
            ("new", "localhost:5")
        ]
    );
    assert_eq!(owned.managed_nodes, ["keep", "new"]);
    assert_eq!(other.managed_nodes, ["other"]);
    assert!(merge_named(&updated, &second, &mut owned, "first").is_err());
    assert_eq!(owned.managed_nodes, ["keep", "new"]);
}

#[test]
fn legacy_source_keeps_its_group_and_cache_after_refresh_or_reload() {
    let old = "[subscription]\nurl='https://example.com/old'\n[subscriptions.primary]\nurl='https://example.com/new'\n";
    let migrate = |text: &str| {
        let mut doc: toml_edit::DocumentMut = text.parse().unwrap();
        astra_convert::normalize_core_fields(&mut doc).unwrap();
        doc.to_string()
    };
    let base = migrate(old);
    let nodes = convert_nodes(&source("cached"), &Options::default(), "test", false).unwrap();
    let mut owned = Subscription::default();
    assert!(merge_named(old, &nodes.core, &mut owned, "__legacy__").is_err());
    let merged = merge_named(&base, &nodes.core, &mut owned, "__legacy__").unwrap();
    let reloaded = restore(&base, &merged).unwrap();
    let doc: toml::Table = toml::from_str(&reloaded).unwrap();
    assert_eq!(
        doc["proxy_groups"]["subscription"]["subscription"].as_str(),
        Some("__legacy__")
    );
    assert_eq!(
        doc["proxy_groups"]["subscription"]["members"][0].as_str(),
        Some("cached")
    );
    assert_eq!(
        doc["proxy_groups"]["primary"]["members"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let legacy_cache = merged.replace("[subscriptions.__legacy__]", "[subscription]");
    assert_eq!(
        toml::from_str::<toml::Table>(&restore(&base, &migrate(&legacy_cache)).unwrap()).unwrap(),
        doc
    );
    let named = old.replace("[subscription]", "[subscriptions.__legacy__]");
    let mut named: toml::Table = toml::from_str(&named).unwrap();
    prepare_groups(&mut named).unwrap();
    assert!(named["proxy_groups"].get("__legacy__").is_some());
    assert!(named["proxy_groups"].get("subscription").is_none());
}

#[test]
fn explicit_migration_preserves_a_local_group_collision_and_source_comments() {
    let old = "subscriptions = { home = { url = 'https://example.org/home' } }\n[subscription]\nurl='https://example.org/old' # keep\n[proxy_groups.subscription]\nmembers=['DIRECT']\n";
    let mut doc: toml_edit::DocumentMut = old.parse().unwrap();
    migrate_legacy_source(&mut doc).unwrap();
    let saved = doc.to_string();
    assert!(saved.contains("# keep"));
    let migrated: toml::Table = toml::from_str(&saved).unwrap();
    assert!(migrated["subscriptions"].get("home").is_some());
    assert!(migrated["subscriptions"].get("__legacy__").is_some());
    assert_eq!(
        migrated["proxy_groups"]["subscription"]["members"][0].as_str(),
        Some("DIRECT")
    );
    assert_eq!(
        migrated["proxy_groups"]["subscription-subscription-1"]["subscription"].as_str(),
        Some("__legacy__")
    );
}

fn source(name: &str) -> String {
    format!("proxies: [{{name: {name}, type: socks5, server: 127.0.0.1, port: 1234}}]\nproxy-groups: [{{name: PROXY, type: select, include-all: true}}]\nrules: ['MATCH,PROXY']")
}
#[test]
fn nested_selection_survives_refresh_and_clears_when_node_disappears() {
    let current = "[subscriptions.remote]\nurl='https://example.com/sub'\n[proxy_groups.parent]\nmembers=['remote']\nselected='chosen'\n";
    let mut owned = Subscription::default();
    let nodes = convert_nodes(&source("chosen"), &Options::default(), "test", false).unwrap();
    let merged = merge_named(current, &nodes.core, &mut owned, "remote").unwrap();
    let doc: toml::Value = toml::from_str(&merged).unwrap();
    assert_eq!(
        doc["proxy_groups"]["parent"]["selected"].as_str(),
        Some("chosen")
    );
    let nodes = convert_nodes(&source("replacement"), &Options::default(), "test", false).unwrap();
    let merged = merge_named(&merged, &nodes.core, &mut owned, "remote").unwrap();
    let doc: toml::Value = toml::from_str(&merged).unwrap();
    assert!(doc["proxy_groups"]["parent"].get("selected").is_none());
}
#[test]
fn providers_membership_filters_and_yaml_anchors() {
    let text = "proxy-providers:\n  remote:\n    type: inline\n    payload:\n      - &node {name: JP, type: socks5, server: localhost, port: 1000}\n      - {<<: *node, name: US}\nproxy-groups:\n  - {name: Asia, type: select, use: [remote], filter: '^JP$'}\n  - {name: All, type: select, include-all-providers: true}\nrules: ['MATCH,Asia']";
    let result = convert_clash(text, &Options::default(), "test").unwrap();
    let core: toml::Value = toml::from_str(&result.core).unwrap();
    assert_eq!(result.nodes, 2);
    assert_eq!(
        core["proxy_groups"]["Asia"]["members"].as_array().unwrap(),
        &[toml::Value::String("JP".into())]
    );
    assert_eq!(
        core["proxy_groups"]["All"]["members"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(convert_clash(
        &text.replace("[remote]", "[unknown]"),
        &Options::default(),
        "test"
    )
    .is_err());
}
#[test]
fn refresh_replaces_owned_nodes_preserves_local_settings_and_manual_selection() {
    let initial = convert_clash(&source("old"), &Options::default(), "test").unwrap();
    let mut ownership = Subscription {
        managed_nodes: vec!["old".into()],
        managed_groups: vec!["PROXY".into()],
        import_groups: true,
        ..Default::default()
    };
    let current = format!("{}\n[tun]\nname='keep'\n", initial.core);
    let remote = convert_clash(&source("new"), &Options::default(), "test").unwrap();
    let merged = merge(&current, &remote.core, &mut ownership).unwrap();
    let table: toml::Value = toml::from_str(&merged).unwrap();
    assert_eq!(table["outbounds"][0]["tag"].as_str(), Some("new"));
    assert_eq!(table["tun"]["name"].as_str(), Some("keep"));
    assert_eq!(ownership.managed_nodes, ["new"]);
    let merged = merge(&merged, &initial.core, &mut ownership).unwrap();
    assert!(!merged.contains("tag = \"new\""));
    let mut local: toml::Table = toml::from_str(&merged).unwrap();
    local["proxy_groups"]["PROXY"]
        .as_table_mut()
        .unwrap()
        .insert("selected".into(), "old".into());
    local["proxy_groups"]["PROXY"]
        .as_table_mut()
        .unwrap()
        .insert("disconnect_on_auto".into(), true.into());
    let updated = merge(
        &toml::to_string(&local).unwrap(),
        &initial.core,
        &mut ownership,
    )
    .unwrap();
    let table: toml::Value = toml::from_str(&updated).unwrap();
    assert_eq!(
        table["proxy_groups"]["PROXY"]["selected"].as_str(),
        Some("old")
    );
    assert_eq!(
        table["proxy_groups"]["PROXY"]["disconnect_on_auto"].as_bool(),
        Some(true)
    );
}
#[test]
fn rejects_empty_conflicting_or_invalid_updates() {
    let config = convert_clash(&source("local"), &Options::default(), "test").unwrap();
    assert!(merge(&config.core, &config.core, &mut Subscription::default()).is_err());
    assert!(merge(&config.core, "outbounds=[]", &mut Subscription::default()).is_err());
    for url in [
        "file:///etc/passwd",
        "https://user:pass@example.com/a",
        "invalid",
    ] {
        assert!(validate_url(url).is_err());
    }
    assert!(Subscription {
        url: "https://example.com/secret".into(),
        interval: 0,
        ..Default::default()
    }
    .validate()
    .is_err());
}
#[test]
fn local_groups_override_remote_groups() {
    let initial = convert_clash(&source("old"), &Options::default(), "test").unwrap();
    let remote = convert_clash(&source("new"), &Options::default(), "test").unwrap();
    let mut ownership = Subscription {
        managed_nodes: vec!["old".into()],
        ..Default::default()
    };
    let result = merge(&initial.core, &remote.core, &mut ownership).unwrap();
    let table: toml::Value = toml::from_str(&result).unwrap();
    assert_eq!(
        table["proxy_groups"]["PROXY"]["include_all"].as_bool(),
        Some(true)
    );
    assert!(ownership.managed_groups.is_empty());
}

#[test]
fn node_import_ignores_remote_dns_rules_groups_and_listeners_by_default() {
    let input = "proxies: [{name: only, type: socks5, server: localhost, port: 1234}]\nproxy-groups: invalid\nrules: invalid\nrule-providers: invalid\nsocks-port: invalid\ntun: {enable: true}\ndns: invalid";
    let converted = convert_nodes(input, &Options::default(), "test", false).unwrap();
    let core: toml::Value = toml::from_str(&converted.core).unwrap();
    assert_eq!(converted.nodes, 1);
    assert_eq!(core["socks5_listen"].as_str(), Some("127.0.0.1:1080"));
    // PROXY plus the built-in DIRECT and REJECT groups.
    assert_eq!(core["proxy_groups"].as_table().unwrap().len(), 3);
    assert_eq!(
        core["proxy_groups"]["DIRECT"]["members"]
            .as_array()
            .unwrap()[0]
            .as_str(),
        Some("DIRECT")
    );
    assert!(core.get("tun").is_none());
    assert!(core.get("dns").is_none());
    assert_eq!(converted.rule_count, 0);
    assert!(convert_nodes(input, &Options::default(), "test", true).is_err());
    let mut owned = Subscription {
        managed_nodes: vec!["only".into()],
        managed_groups: vec!["PROXY".into()],
        ..Default::default()
    };
    let mut current: toml::Table = toml::from_str(&converted.core).unwrap();
    current["proxy_groups"]["PROXY"]
        .as_table_mut()
        .unwrap()
        .insert("filter".into(), "^new$".into());
    let incoming = convert_clash(&source("new"), &Options::default(), "test").unwrap();
    let merged = merge(
        &toml::to_string(&current).unwrap(),
        &incoming.core,
        &mut owned,
    )
    .unwrap();
    let proxy: toml::Value = toml::from_str(&merged).unwrap();
    assert_eq!(
        proxy["proxy_groups"]["PROXY"]["filter"].as_str(),
        Some("^new$")
    );
    assert!(owned.managed_groups.is_empty());
}

#[test]
fn file_provider_resolves_against_input_directory() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("astra-provider-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("nodes.yaml");
    std::fs::write(&path, source("node")).unwrap();
    let result = convert_clash("proxy-providers: {p: {type: file, path: nodes.yaml}}\nproxy-groups: [{name: PROXY, type: select, use: [p]}]", &Options { base_dir: directory.clone(), ..Default::default() }, "test");
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(directory).unwrap();
    assert_eq!(result.unwrap().nodes, 1);
}
#[test]
fn http_provider_download_and_error_redaction() {
    use std::io::{Read, Write};
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = server.local_addr().unwrap();
    let thread = std::thread::spawn(move || {
        for status in [200, 403] {
            let (mut stream, _) = server.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .unwrap();
            let mut request = vec![];
            while !request.ends_with(b"\r\n\r\n") {
                let mut b = [0];
                stream.read_exact(&mut b).unwrap();
                request.push(b[0]);
            }
            assert!(String::from_utf8(request)
                .unwrap()
                .to_ascii_lowercase()
                .contains("user-agent: test-agent"));
            let body = source("remote");
            write!(
                stream,
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let yaml = format!("proxy-providers: {{p: {{type: http, url: 'http://{address}/provider?token=secret'}}}}\nproxy-groups: [{{name: PROXY, type: select, use: [p]}}]");
    assert_eq!(
        convert_clash(&yaml, &Options::default(), "test-agent")
            .unwrap()
            .nodes,
        1
    );
    let error = convert_clash(&yaml, &Options::default(), "test-agent")
        .err()
        .unwrap();
    assert!(!format!("{error:#}").contains("secret"));
    thread.join().unwrap();
}

#[test]
fn injected_download_covers_subscription_and_nested_http_provider() {
    use astra_convert::subscription::{fetch_with, Subscription};
    let calls = std::cell::RefCell::new(Vec::new());
    let result = fetch_with(
        &Subscription {
            url: "https://subscription.test/list".into(),
            ..Default::default()
        },
        std::path::Path::new("."),
        &|url, _agent| {
            calls.borrow_mut().push(url.to_owned());
            Ok(if url.ends_with("/list") {
                "proxy-providers: {p: {type: http, url: 'https://provider.test/nodes'}}".into()
            } else {
                source("remote")
            })
        },
    )
    .unwrap();
    assert_eq!(result.nodes, 1);
    assert_eq!(
        *calls.borrow(),
        [
            "https://subscription.test/list",
            "https://provider.test/nodes"
        ]
    );
}

#[test]
fn fetch_diagnostics_distinguish_html_yaml_and_unsupported_nodes() {
    let config = Subscription {
        url: "https://example.com/private?token=secret".into(),
        ..Default::default()
    };
    for (body, expected) in [
        (
            "<!doctype html><html>login token=body-secret</html>",
            "HTML/XML",
        ),
        ("proxies: [", "YAML at line"),
        (
            "proxies: [{name: bad, type: imaginary, server: 127.0.0.1, port: 1234, password: body-secret}]",
            "不支持的协议 imaginary",
        ),
    ] {
        let error = fetch_with(&config, std::path::Path::new("."), &|_, _| Ok(body.into()))
            .err()
            .unwrap();
        let diagnostic = diagnostics::error(&error);
        assert!(diagnostic.contains(expected), "{diagnostic}");
        assert!(
            !diagnostic.contains("body-secret") && !diagnostic.contains("token=secret"),
            "{diagnostic}"
        );
    }
    let error = fetch_with(&config, std::path::Path::new("."), &|_, _| {
        Err(anyhow::anyhow!("connection refused"))
    })
    .err()
    .unwrap();
    assert!(diagnostics::error(&error).contains("download subscription: connection refused"));
}

#[test]
fn remote_subscriptions_accept_http_refuse_downgrade_and_local_files() {
    use astra_convert::subscription::{fetch_with, validate_redirect, Subscription};
    for url in [
        "http://example.com/sub",
        "http://192.168.1.1/sub",
        "http://[fd00::1]/sub",
        "https://example.com/sub",
        "http://127.0.0.1:8080/sub",
        "http://localhost/sub",
        "http://[::1]/sub",
    ] {
        assert!(validate_url(url).is_ok(), "{url}");
    }
    for url in [
        "http://user:pass@example.com/sub",
        "ftp://example.com/sub",
        "file:///etc/passwd",
    ] {
        assert!(validate_url(url).is_err(), "{url}");
    }
    assert!(validate_redirect("https://example.com/a", "http://127.0.0.1/b").is_err());
    assert!(validate_redirect("https://example.com/a", "https://cdn.example.com/b").is_ok());
    assert!(validate_redirect("http://example.com/a", "http://cdn.example.com/b").is_ok());
    assert!(validate_redirect("http://example.com/a", "https://cdn.example.com/b").is_ok());
    let error = fetch_with(
        &Subscription {
            url: "https://subscription.test/list".into(),
            ..Default::default()
        },
        std::path::Path::new("."),
        &|_, _| Ok("proxy-providers: {p: {type: file, path: /etc/passwd}}".into()),
    )
    .err()
    .unwrap();
    assert!(
        format!("{error:#}").contains("local file providers"),
        "{error:#}"
    );
}

#[test]
fn subscription_update_proxy_defaults_and_round_trips() {
    let defaults: Subscription = toml::from_str("url='https://example.com/sub'").unwrap();
    assert_eq!(defaults.proxy, "PROXY");
    assert!(!defaults.import_groups);
    for proxy in ["DIRECT", "custom-group", "node"] {
        let config: Subscription =
            toml::from_str(&format!("url='https://example.com/sub'\nproxy='{proxy}'")).unwrap();
        config.validate().unwrap();
        let restored: Subscription = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(restored.proxy, proxy);
    }
    let mut invalid = defaults;
    invalid.proxy = " ".into();
    assert!(invalid.validate().is_err());
}

#[test]
fn subscription_node_file_name_sanitizes_and_avoids_collisions() {
    use std::collections::HashSet;
    let mut reserved = HashSet::from([
        "core.hk.nodes.toml".to_owned(),
        "core.HK-2.nodes.toml".to_owned(),
    ]);
    assert_eq!(
        subscription_node_file_name("core", "us", &reserved),
        "core.us.nodes.toml"
    );
    assert_eq!(
        subscription_node_file_name("core", "hk", &reserved),
        "core.hk-3.nodes.toml"
    );
    assert_eq!(
        subscription_node_file_name("core", "my sub/1:test?", &reserved),
        "core.my-sub-1-test.nodes.toml"
    );
    assert_eq!(
        subscription_node_file_name("core", "", &reserved),
        "core.subscription.nodes.toml"
    );
    reserved.insert("core.nodes.toml".into());
    assert_ne!(
        subscription_node_file_name("core", "", &reserved),
        "core.nodes.toml"
    );
}

#[test]
fn migrate_subscriptions_to_node_files_handles_none_overlay_groups_and_legacy() {
    use astra_model::config::{
        nodes::validate_nodes_text,
        protocol::OutboundConfig,
        proxy::ProxyConfig,
        subscription::{SubscriptionOverlay, SubscriptionOverlayCache},
    };
    use astra_model::groups::{Group, Mode};
    use std::collections::{BTreeMap, HashSet};

    // 1. No subscriptions -> Ok(None)
    let plain = "socks5_listen = '127.0.0.1:1080'\n";
    assert!(migrate_subscriptions_to_node_files("core", plain, &HashSet::new(), None)
        .unwrap()
        .is_none());
    let empty_subs = "socks5_listen = '127.0.0.1:1080'\n[subscriptions]\n";
    assert!(migrate_subscriptions_to_node_files("core", empty_subs, &HashSet::new(), None)
        .unwrap()
        .is_none());

    // 2. Multiple subscriptions, overlay nodes/groups, subscription proxy_groups, and existing PROXY ref.
    let core_toml = r#"# top comment
socks5_listen = "127.0.0.1:1080"
node_files = ["manual.nodes.toml"]

[subscriptions.hk]
url = "https://example.com/hk"

[subscriptions.jp]
url = "https://example.com/jp"
import_groups = true

[proxy_groups.PROXY]
mode = "select"
members = ["hk", "jp"]

[proxy_groups.hk]
subscription = "hk"
mode = "select"
include_in_proxy = true

[proxy_groups.jp]
subscription = "jp"
mode = "auto"
"#;
    let hk_node = OutboundConfig::Socks5 {
        tag: "hk-1".into(),
        dialer_proxy: None,
        server: "127.0.0.1:2001".into(),
        username: None,
        password: None,
    };
    let overlay = SubscriptionOverlayCache::new(BTreeMap::from([(
        "hk".into(),
        SubscriptionOverlay {
            url: "https://example.com/hk".into(),
            outbounds: vec![hk_node],
            groups: BTreeMap::new(),
            managed_nodes: vec!["hk-1".into()],
            managed_groups: vec![],
        },
    )]));
    let reserved = HashSet::from(["core.hk.nodes.toml".into()]);
    let migrated =
        migrate_subscriptions_to_node_files("core", core_toml, &reserved, Some(&overlay))
            .unwrap()
            .expect("should migrate");

    assert!(migrated.core_toml.contains("# top comment"));
    let parsed_core: ProxyConfig = toml::from_str(&migrated.core_toml).unwrap();
    assert!(parsed_core.subscriptions.is_empty());
    assert_eq!(
        parsed_core.node_files,
        ["manual.nodes.toml", "core.hk-2.nodes.toml", "core.jp.nodes.toml"]
    );
    assert_eq!(parsed_core.proxy_groups["PROXY"].members, ["hk", "jp"]);
    assert!(!parsed_core.proxy_groups.contains_key("hk"));
    assert!(!parsed_core.proxy_groups.contains_key("jp"));

    assert_eq!(migrated.node_files.len(), 2);
    let hk_file = &migrated.node_files[0];
    assert_eq!(hk_file.name, "hk");
    assert_eq!(hk_file.file_name, "core.hk-2.nodes.toml");
    let hk_cfg = validate_nodes_text(&hk_file.nodes_toml).unwrap();
    assert_eq!(hk_cfg.outbounds.len(), 1);
    assert_eq!(hk_cfg.outbounds[0].tag(), "hk-1");
    assert_eq!(hk_cfg.proxy_groups["hk"].members, ["hk-1"]);
    assert!(hk_cfg.proxy_groups["hk"].subscription.is_none());

    let jp_file = &migrated.node_files[1];
    assert_eq!(jp_file.name, "jp");
    assert_eq!(jp_file.file_name, "core.jp.nodes.toml");
    let jp_cfg = validate_nodes_text(&jp_file.nodes_toml).unwrap();
    assert!(jp_cfg.outbounds.is_empty());
    assert_eq!(jp_cfg.proxy_groups["jp"].mode, Mode::Auto);
    assert!(jp_cfg.proxy_groups["jp"].include_all);
    assert!(jp_cfg.proxy_groups["jp"].subscription.is_none());

    // 3. Legacy [subscription] table migrates to <stem>.__legacy__.nodes.toml cleanly.
    let legacy_toml = "socks5_listen = '127.0.0.1:1080'\n[subscription]\nurl = 'https://example.com/legacy'\n";
    let legacy_res =
        migrate_subscriptions_to_node_files("mycore", legacy_toml, &HashSet::new(), None)
            .unwrap()
            .unwrap();
    let legacy_core: ProxyConfig = toml::from_str(&legacy_res.core_toml).unwrap();
    assert!(legacy_core.subscriptions.is_empty());
    assert_eq!(legacy_core.node_files, ["mycore.__legacy__.nodes.toml"]);
    assert_eq!(legacy_res.node_files[0].name, "__legacy__");
    let legacy_nodes = validate_nodes_text(&legacy_res.node_files[0].nodes_toml).unwrap();
    assert_eq!(
        legacy_nodes.subscription.as_ref().unwrap().url,
        "https://example.com/legacy"
    );
    let _ = Group::default();
}
