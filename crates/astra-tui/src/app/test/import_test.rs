use super::*;
pub struct Fixture(pub PathBuf);
impl Fixture {
    pub fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "astra-import-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }
    pub fn write(&self, name: &str, text: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
#[test]
fn selected_nodes_keep_source_order_nested_tables_and_only_selected_conflicts() {
    let current = "# keep draft\nauto_start=true\nsocks5_listen='127.0.0.1:1080'\n[[outbounds]]\ntag='old'\nkind='direct'\n";
    let source = "auto_start=false\nsocks5_listen='0.0.0.0:9999'\n[[outbounds]]\ntag='old'\nkind='direct'\n[[outbounds]]\ntag='first'\nkind='native'\n[outbounds.config]\nprotocol='vless'\nserver='first.example'\n[outbounds.config.tls]\nserver_name='first.example'\n[[outbounds]]\ntag='second'\nkind='native'\n[outbounds.config]\nprotocol='trojan'\nserver='second.example'\n[outbounds.config.transport]\nkind='ws'\npath='/second'\n[subscriptions.remote]\nurl='https://example.test/sub'\n";
    let candidates = node_candidates_at(source, Path::new(".")).unwrap();
    assert_eq!(candidates.tags, ["old", "first", "second"]);
    let preview: toml::Table = toml::from_str(&candidates.text).unwrap();
    assert_eq!(preview.len(), 1);
    let merged = merge_selected_nodes(current, &candidates, &[2, 1], MergeMode::Append).unwrap();
    assert!(merged.text.contains("# keep draft"));
    let value: toml::Value = toml::from_str(&merged.text).unwrap();
    assert_eq!(value["auto_start"].as_bool(), Some(true));
    assert_eq!(value["socks5_listen"].as_str(), Some("127.0.0.1:1080"));
    assert!(value.get("subscriptions").is_none());
    let nodes = value["outbounds"].as_array().unwrap();
    assert_eq!(
        nodes
            .iter()
            .map(|n| n["tag"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["old", "first", "second"]
    );
    assert_eq!(
        nodes[1]["config"]["tls"]["server_name"].as_str(),
        Some("first.example")
    );
    assert_eq!(
        nodes[2]["config"]["transport"]["path"].as_str(),
        Some("/second")
    );
    assert!(nodes[2]["config"].get("tls").is_none());
    assert!(merge_selected_nodes(current, &candidates, &[0, 1], MergeMode::Append).is_err());
}

#[test]
fn selected_nodes_validate_indices_duplicate_tags_and_merge_modes() {
    let source =
        "outbounds=[{tag='edge',kind='socks5',server='new:1080'}, {tag='other',kind='direct'}]";
    let mut candidates = node_candidates_at(source, Path::new(".")).unwrap();
    let current = "auto_start=true\noutbounds=[{tag='edge',kind='socks5',server='old:1080'}]";
    for selected in [&[][..], &[0, 0][..], &[2][..]] {
        assert!(merge_selected_nodes(current, &candidates, selected, MergeMode::Append).is_err());
    }
    for selected in [&[1][..], &[0, 1][..]] {
        assert!(
            merge_selected_nodes(current, &candidates, selected, MergeMode::Overwrite(0)).is_err()
        );
    }
    let replaced =
        merge_selected_nodes(current, &candidates, &[0], MergeMode::Overwrite(0)).unwrap();
    let value: toml::Value = toml::from_str(&replaced.text).unwrap();
    assert_eq!(value["outbounds"][0]["server"].as_str(), Some("new:1080"));
    assert_eq!(value["outbounds"].as_array().unwrap().len(), 1);
    let replaced = merge_selected_nodes(current, &candidates, &[1], MergeMode::Replace).unwrap();
    let value: toml::Value = toml::from_str(&replaced.text).unwrap();
    assert_eq!(value["outbounds"][0]["tag"].as_str(), Some("other"));
    assert_eq!(value["auto_start"].as_bool(), Some(true));
    candidates.tags[0] = "changed".into();
    assert!(merge_selected_nodes(current, &candidates, &[0], MergeMode::Overwrite(0)).is_err());

    let duplicate = node_candidates_at(
        "outbounds=[{tag='same',kind='direct'}, {tag='same',kind='direct'}]",
        Path::new("."),
    )
    .unwrap();
    assert!(merge_selected_nodes("", &duplicate, &[1], MergeMode::Append).is_ok());
    assert!(merge_selected_nodes("", &duplicate, &[0, 1], MergeMode::Append).is_err());
}

#[test]
fn node_candidates_accept_multiple_dropped_paths_and_snapshot_files() {
    let fixture = Fixture::new();
    let first = fixture.write("节点 one.toml", "outbounds=[{tag='one',kind='direct'}]");
    fixture.write(
        "two.yaml",
        "proxies:\n  - {name: two, type: socks5, server: 127.0.0.1, port: 1080}\n",
    );
    for input in [
        "\"节点 one.toml\" 'two.yaml'",
        "& '节点 one.toml'\n\"two.yaml\"",
    ] {
        let candidates = node_candidates_at(input, &fixture.0).unwrap();
        assert_eq!(candidates.tags, ["one", "two"]);
    }
    for input in ["节点 one.toml", "\"节点 one.toml\"", "& '节点 one.toml'"] {
        assert_eq!(node_candidates_at(input, &fixture.0).unwrap().tags, ["one"]);
    }
    fixture.write(
        "two.yaml three.toml",
        "outbounds=[{tag='single path',kind='direct'}]",
    );
    assert_eq!(
        node_candidates_at("two.yaml three.toml", &fixture.0)
            .unwrap()
            .tags,
        ["single path"]
    );
    let candidates = node_candidates_at("\"节点 one.toml\" two.yaml", &fixture.0).unwrap();
    std::fs::write(first, "broken after preview").unwrap();
    let imported = merge_selected_nodes(
        "socks5_listen='127.0.0.1:1080'",
        &candidates,
        &[0],
        MergeMode::Append,
    )
    .unwrap();
    assert_eq!(
        toml::from_str::<toml::Value>(&imported.text).unwrap()["outbounds"][0]["tag"].as_str(),
        Some("one")
    );
    for input in ["two.yaml missing.toml", "two.yaml '节点 one.toml'"] {
        assert!(node_candidates_at(input, &fixture.0).is_err());
    }
}

#[test]
fn node_candidates_keep_conversion_warnings_and_support_share_links() {
    let yaml = "\"proxies\":\n  - {name: good, type: socks5, server: 127.0.0.1, port: 1080}\n  - {name: unsupported, type: unknown, server: 127.0.0.1, port: 1080}\n";
    let candidates = node_candidates_at(yaml, Path::new(".")).unwrap();
    assert_eq!(candidates.tags, ["good"]);
    assert!(candidates
        .warnings
        .iter()
        .any(|warning| warning.contains("unsupported")));
    let merged = merge_selected_nodes(
        "socks5_listen='127.0.0.1:1080'",
        &candidates,
        &[0],
        MergeMode::Append,
    )
    .unwrap();
    assert_eq!(merged.warnings, candidates.warnings);
    let link = "vless://00000000-0000-4000-8000-000000000001@example.com:443?security=tls&sni=example.com&type=ws&path=%2Fhello#first";
    let links = format!("{link}\n{}", link.replace("#first", "#second"));
    let candidates = node_candidates_at(&links, Path::new(".")).unwrap();
    assert_eq!(candidates.tags, ["first", "second"]);
    let merged = merge_selected_nodes(
        "socks5_listen='127.0.0.1:1080'",
        &candidates,
        &[1],
        MergeMode::Append,
    )
    .unwrap();
    let node = &toml::from_str::<toml::Value>(&merged.text).unwrap()["outbounds"][0];
    assert_eq!(node["tag"].as_str(), Some("second"));
    assert_eq!(node["config"]["transport"]["path"].as_str(), Some("/hello"));
}

#[test]
fn quoted_reality_batch_candidates_and_selected_merge_preserve_native_fields() {
    const PUBLIC_KEY: &str = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA";
    let lines = [
            "%F0%9F%8C%8F%20%E9%A6%99%E6%B8%AF",
            "%F0%9F%9A%80%20%E6%97%A5%E6%9C%AC",
            "%F0%9F%8C%9F%20%E6%96%B0%E5%8A%A0%E5%9D%A1",
        ].iter().enumerate().map(|(index, label)| {
            let number = index + 1;
            format!("vless://00000000-0000-4000-8000-00000000000{number}@edge{number}.example.invalid:443?encryption=none&headerType=&spx=%2F&fp=chrome&type=tcp&flow=xtls-rprx-vision&security=reality&sni=front.example.invalid&sid=abcd&pbk={PUBLIC_KEY}#{label}")
        }).collect::<Vec<_>>().join("\n");
    let current = "# keep draft\nsocks5_listen='127.0.0.1:1080'\n";
    for quote in ['"', '\''] {
        let batch = format!("{quote}{lines}{quote}");
        assert!(astra_convert::share::is_share(&batch));
        let candidates = node_candidates_at(&batch, Path::new(".")).unwrap();
        assert_eq!(candidates.tags, ["🌏 香港", "🚀 日本", "🌟 新加坡"]);
        assert_eq!(
            links(&batch, Kind::Core, current).unwrap().warnings,
            candidates.warnings
        );
        let imported =
            merge_selected_nodes(current, &candidates, &[2, 0], MergeMode::Append).unwrap();
        assert!(imported.text.contains("# keep draft"));
        let document: toml::Value = toml::from_str(&imported.text).unwrap();
        assert_eq!(document["socks5_listen"].as_str(), Some("127.0.0.1:1080"));
        let nodes = document["outbounds"].as_array().unwrap();
        assert_eq!(nodes.len(), 2);
        for (node, number, label) in [(&nodes[0], 1, "🌏 香港"), (&nodes[1], 3, "🌟 新加坡")]
        {
            assert_eq!(node["tag"].as_str(), Some(label));
            assert_eq!(node["kind"].as_str(), Some("native"));
            let config = &node["config"];
            assert_eq!(config["protocol"].as_str(), Some("vless"));
            assert_eq!(
                config["server"].as_str(),
                Some(format!("edge{number}.example.invalid").as_str())
            );
            assert_eq!(config["port"].as_integer(), Some(443));
            assert_eq!(
                config["uuid"].as_str(),
                Some(format!("00000000-0000-4000-8000-00000000000{number}").as_str())
            );
            assert_eq!(config["encryption"].as_str(), Some("none"));
            assert_eq!(config["flow"].as_str(), Some("xtls-rprx-vision"));
            assert_eq!(
                config["tls"]["server_name"].as_str(),
                Some("front.example.invalid")
            );
            assert_eq!(config["tls"]["fingerprint"].as_str(), Some("chrome"));
            assert_eq!(
                config["tls"]["reality_public_key"].as_str(),
                Some(PUBLIC_KEY)
            );
            assert_eq!(config["tls"]["reality_short_id"].as_str(), Some("abcd"));
            assert!(config.get("transport").is_none());
        }
    }
}

#[test]
fn node_candidates_reject_bad_sources_and_bound_cumulative_file_sizes() {
    let fixture = Fixture::new();
    let padding = format!(
        "# {}\noutbounds=[{{tag='edge',kind='direct'}}]",
        "x".repeat(LIMIT / 2)
    );
    fixture.write("first.toml", &padding);
    fixture.write("second.toml", &padding);
    assert!(node_candidates_at("first.toml", &fixture.0).is_ok());
    assert!(node_candidates_at("first.toml second.toml", &fixture.0).is_err());
    fixture.write("bad.toml", "outbounds=[");
    fixture.write("binary.toml", [0xff, 0xfe]);
    for input in [
        "first.toml bad.toml",
        "first.toml binary.toml",
        "",
        "outbounds=[]",
        "outbounds=[{kind='direct'}]",
    ] {
        assert!(node_candidates_at(input, &fixture.0).is_err(), "{input}");
    }
    assert!(node_candidates_at(&"x".repeat(LIMIT + 1), &fixture.0).is_err());
    let candidates =
        node_candidates_at("outbounds=[{tag='edge',kind='direct'}]", &fixture.0).unwrap();
    assert!(
        merge_selected_nodes(&"x".repeat(LIMIT + 1), &candidates, &[0], MergeMode::Append).is_err()
    );
}

#[test]
fn share_links_append_without_replacing_draft_or_local_settings() {
    let link = "vless://00000000-0000-4000-8000-000000000001@example.com:443?security=tls&sni=example.com&type=xhttp&mode=auto&path=%2Fhello#new-node";
    let current = "# keep comment\nsocks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='socks5'\ntag='local'\nserver='localhost:1234'\n[subscriptions.local]\nurl='https://example.com/sub'\n";
    let imported = links(link, Kind::Core, current).unwrap();
    assert!(imported.text.contains("# keep comment"));
    let doc: toml::Value = toml::from_str(&imported.text).unwrap();
    assert_eq!(doc["outbounds"].as_array().unwrap().len(), 2);
    assert_eq!(
        doc["subscriptions"]["local"]["url"].as_str(),
        Some("https://example.com/sub")
    );
    assert!(links(link, Kind::Core, &imported.text).is_err());
    assert!(links(link, Kind::Server, current).is_err());
}
#[test]
fn fragment_helpers_append_nodes_rules_and_sets_with_conflict_checks() {
    let node = "[[outbounds]]\nkind='socks5'\ntag='new'\nserver='127.0.0.1:1'\n";
    let imported = load_node(node, "[[outbounds]]\ntag='old'\nkind='direct'\n").unwrap();
    let value: toml::Value = toml::from_str(&imported.text).unwrap();
    assert_eq!(value["outbounds"].as_array().unwrap().len(), 2);
    assert!(load_node(node, &imported.text).is_err());

    let rules = "[[rules]]\nkind='domain_suffix'\nvalue='example.com'\naction='direct'\n[rule_sets.ads]\nbehavior='domain'\n";
    let imported = load_rules(rules, "default_action='direct'\n").unwrap();
    let value: toml::Value = toml::from_str(&imported.text).unwrap();
    assert_eq!(value["rules"].as_array().unwrap().len(), 1);
    assert_eq!(
        value["rule_sets"]["ads"]["behavior"].as_str(),
        Some("domain")
    );
    assert!(load_rules(rules, &imported.text).is_err());
    assert!(load_rules("[rule_sets.ads]\nbehavior='ip'\n[[rules]]\nkind='ip_cidr'\nvalue='127.0.0.1/32'\naction='direct'\n", &imported.text).is_err());
}

#[test]
fn appended_native_nodes_keep_nested_tables_with_their_node() {
    let link = "vless://00000000-0000-4000-8000-000000000001@example.com:443?security=tls&sni=example.com&type=xhttp&mode=auto&path=%2Fhello#first";
    let current = "socks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='native'\ntag='existing'\n[outbounds.config]\nprotocol='vless'\nserver='old.example:443'\n[outbounds.config.tls]\nenabled=true\nserver_name='old.example'\n";
    let first = links(link, Kind::Core, current).unwrap();
    let second = links(&link.replace("#first", "#second"), Kind::Core, &first.text).unwrap();
    let doc: toml::Value = toml::from_str(&second.text).unwrap();
    let nodes = doc["outbounds"].as_array().unwrap();
    assert_eq!(nodes.len(), 3);
    assert_eq!(
        nodes[0]["config"]["server"].as_str(),
        Some("old.example:443")
    );
    for (node, tag) in nodes[1..].iter().zip(["first", "second"]) {
        assert_eq!(node["tag"].as_str(), Some(tag));
        assert_eq!(
            node["config"]["tls"]["server_name"].as_str(),
            Some("example.com")
        );
        assert_eq!(node["config"]["transport"]["path"].as_str(), Some("/hello"));
    }
}
#[test]
fn dropped_paths_handle_spaces_unicode_quotes_and_powershell_prefix_without_shell() {
    let directory = std::env::current_dir().unwrap();
    for text in [
        "配置 file.toml",
        "\"配置 file.toml\"",
        "'配置 file.toml'",
        "& '配置 file.toml'",
    ] {
        assert_eq!(
            path(text, &directory).unwrap(),
            directory.join("配置 file.toml")
        );
    }
    for text in ["", "\"\"", "'a.toml'\n'b.toml'", "a\0.toml"] {
        assert!(path(text, &directory).is_err());
    }
    assert!(path("'", &directory).is_ok()); // A literal filename; never panic on one quote.
}
#[test]
fn native_import_strips_routing_with_warning_and_routing_file_imports_all_formats() {
    let fixture = Fixture::new();
    for sets in [
        "[routing.rule_sets.local]\npath='lists/local.yaml'\n",
        "[routing.rule_sets]\nlocal={path='lists/local.yaml'}\n",
    ] {
        let path = fixture.write("核心 TOML.toml", format!("\u{feff}# keep me\nsocks5_listen='127.0.0.1:1080'\n[routing]\ndefault_action='direct'\ngeoip_database='Country.mmdb'\ngeosite_database='geosite.dat'\n{sets}"));
        let core_imported = load(&path, Kind::Core, "").unwrap();
        assert!(core_imported.text.contains("# keep me"));
        let core_doc: toml::Value = toml::from_str(&core_imported.text).unwrap();
        assert!(core_doc.get("routing").is_none());
        assert!(core_imported
            .warnings
            .iter()
            .any(|w| w.contains("Ignored [routing]")));

        let routing_imported =
            routing_file_at(path.to_str().unwrap(), &fixture.0, Some("proxy:PROXY")).unwrap();
        let doc: toml::Value = toml::from_str(&routing_imported.text).unwrap();
        assert_eq!(
            doc["geoip_database"].as_str().unwrap(),
            fixture.0.join("Country.mmdb").to_str().unwrap()
        );
        assert_eq!(
            doc["rule_sets"]["local"]["path"].as_str().unwrap(),
            fixture.0.join("lists/local.yaml").to_str().unwrap()
        );
    }

    let legacy_rule = fixture.write(
        "legacy.rule.toml",
        "socket='r.sock'\nauto_start=true\nwatch_config=true\ndefault_action='direct'\n[[rules]]\nkind='domain_suffix'\nvalue='example.com'\naction='direct'\n",
    );
    let legacy_imported = routing_file_at(legacy_rule.to_str().unwrap(), &fixture.0, None).unwrap();
    let legacy_doc: toml::Value = toml::from_str(&legacy_imported.text).unwrap();
    assert!(legacy_doc.get("socket").is_none());
    assert!(legacy_doc.get("auto_start").is_none());
    assert!(legacy_doc.get("watch_config").is_none());
    assert_eq!(legacy_doc["rules"].as_array().unwrap().len(), 1);
}
#[test]
fn mihomo_import_splits_core_and_routing_and_stays_offline() {
    let fixture = Fixture::new();
    let path = fixture.write("配置.yml", "socks-port: 1088\nproxies:\n  - {name: edge, type: socks5, server: 127.0.0.1, port: 1080}\nrule-providers:\n  local: {type: file, behavior: domain, path: './local.yaml'}\nrules:\n  - RULE-SET,local,edge\n  - GEOSITE,cn,DIRECT\n  - MATCH,edge\n");
    let imported = load(&path, Kind::Core, "").unwrap();
    assert!(!imported.warnings.is_empty());
    let core: toml::Value = toml::from_str(&imported.text).unwrap();
    assert_eq!(core["outbounds"][0]["tag"].as_str(), Some("edge"));
    assert!(core.get("routing").is_none());

    let routing = routing_file_at(path.to_str().unwrap(), &fixture.0, None).unwrap();
    let routing_doc: toml::Value = toml::from_str(&routing.text).unwrap();
    assert_eq!(routing_doc["rules"][1]["kind"].as_str(), Some("geosite"));
    assert_eq!(
        routing_doc["rule_sets"]["local"]["path"].as_str().unwrap(),
        fixture.0.join("./local.yaml").to_str().unwrap()
    );
    assert!(!fixture.0.join("geosite").exists());
}
#[test]
fn invalid_wrong_core_large_and_unsupported_inputs_are_rejected() {
    let fixture = Fixture::new();
    for (name, text, kind) in [
        (
            "legacy_rule.toml",
            "socket='r'\ndefault_action='direct'\n",
            Kind::Core,
        ),
        (
            "server.toml",
            "[[listeners]]\ntag='a'\nprotocol='socks5'\nlisten='127.0.0.1:1080'\n",
            Kind::Core,
        ),
        (
            "wrong_server.toml",
            "socks5_listen='127.0.0.1:1080'\n",
            Kind::Server,
        ),
        ("bad.toml", "[routing\n", Kind::Core),
        ("empty.yaml", "", Kind::Core),
        ("bad.yml", "rules: ['UNSUPPORTED,test,DIRECT']", Kind::Core),
        ("invalid_content.txt", "this is not valid toml or yaml [", Kind::Core),
    ] {
        assert!(
            load(&fixture.write(name, text), kind, "").is_err(),
            "{name}"
        );
    }
    assert!(load(
        &fixture.write("large.toml", vec![b'a'; LIMIT + 1]),
        Kind::Core,
        ""
    )
    .is_err());
    assert!(load(&fixture.write("binary.toml", [0xff, 0xfe]), Kind::Core, "").is_err());
}

#[test]
fn merge_rules_at_and_rules_into_routing_import_fragments_and_yaml() {
    let fixture = Fixture::new();
    let base_routing = "default_action='direct'\n[[rules]]\nkind='domain_exact'\nvalue='keep.example'\naction='direct'\n";
    let merged = rules_into_routing(
        "[[rules]]\nkind='rule_set'\nvalue='ads'\naction='block'\n[rule_sets.ads]\nbehavior='domain'\npath='ads.txt'\n",
        &fixture.0,
        base_routing,
    )
    .unwrap();
    let doc: toml::Value = toml::from_str(&merged.text).unwrap();
    assert_eq!(doc["rules"].as_array().unwrap().len(), 2);
    assert_eq!(
        doc["rule_sets"]["ads"]["path"].as_str().unwrap(),
        fixture.0.join("ads.txt").to_str().unwrap()
    );

    let replaced = merge_rules_at(
        "rules: ['DOMAIN,only.example,REJECT', 'MATCH,DIRECT']\n",
        &fixture.0,
        &merged.text,
        MergeMode::Replace,
    )
    .unwrap();
    let doc: toml::Value = toml::from_str(&replaced.text).unwrap();
    assert_eq!(doc["rules"].as_array().unwrap().len(), 1);
    assert_eq!(doc["rules"][0]["value"].as_str(), Some("only.example"));
}

#[test]
fn import_config_splits_mihomo_three_file_bundle_and_nodes_file_at_imports_nodes() {
    let fixture = Fixture::new();
    let yml = fixture.write(
        "clash.yaml",
        "mixed-port: 7890\nproxies:\n  - { name: hk-1, type: ss, server: 1.1.1.1, port: 443, cipher: aes-128-gcm, password: pw }\nproxy-groups:\n  - { name: Proxy, type: select, proxies: [hk-1] }\nrules:\n  - DOMAIN,example.com,Proxy\n  - MATCH,DIRECT\n",
    );
    let bundle = import_config(&yml, Kind::Core, "").unwrap();
    assert!(bundle.core_toml.contains("proxy_groups"));
    assert!(!bundle.core_toml.contains("[[outbounds]]"));
    let nodes = bundle.nodes_toml.expect("expected nodes.toml");
    assert!(nodes.contains("hk-1"));
    let routing = bundle.routing_toml.expect("expected routing.toml");
    assert!(routing.contains("example.com"));

    let nodes_path = fixture.write(
        "extra.nodes.toml",
        "[[outbounds]]\ntag='ext'\nkind='socks5'\nserver='127.0.0.1:1080'\n",
    );
    let imported_nodes = nodes_file_at(nodes_path.to_str().unwrap(), &fixture.0).unwrap();
    assert!(imported_nodes.text.contains("ext"));
    assert!(!imported_nodes.text.contains("socks5_listen"));
}

#[test]
fn suffix_free_content_detection_supports_txt_extensionless_and_space_filenames() {
    let fixture = Fixture::new();

    // 1. Valid TOML stored in `.txt` and extensionless files is accepted purely by content.
    for filename in ["data.txt", "raw_core"] {
        let toml_path = fixture.write(filename, "socks5_listen='127.0.0.1:1080'\n");
        let loaded = load(&toml_path, Kind::Core, "").unwrap();
        assert!(loaded.text.contains("socks5_listen"), "{filename}");
        let cfg = import_config(&toml_path, Kind::Core, "").unwrap();
        assert!(cfg.core_toml.contains("socks5_listen"), "{filename}");
    }

    // 2. Clash YAML with space before extension (`clash-verge .yaml`), `.txt`, or extensionless
    // preserves both [[outbounds]] and [proxy_groups] in nodes_file_at and node_candidates_at.
    let clash_yaml = "\
mixed-port: 7890
proxies:
  - { name: us-1, type: ss, server: 1.1.1.1, port: 443, cipher: aes-128-gcm, password: pw }
  - { name: jp-1, type: socks5, server: 2.2.2.2, port: 1080 }
proxy-groups:
  - { name: AUTO-IPv4-First, type: url-test, proxies: [us-1, jp-1], url: 'http://www.gstatic.com/generate_204', interval: 300 }
  - { name: PROXY, type: select, proxies: [AUTO-IPv4-First, us-1, jp-1, DIRECT] }
rules:
  - DOMAIN,example.com,PROXY
  - MATCH,DIRECT
";
    for filename in ["clash-verge .yaml", "clash.txt", "clash_no_ext"] {
        let yaml_path = fixture.write(filename, clash_yaml);
        let nodes = nodes_file_at(yaml_path.to_str().unwrap(), &fixture.0).unwrap();
        let nodes_val: toml::Value = toml::from_str(&nodes.text).unwrap();
        assert_eq!(nodes_val["outbounds"].as_array().unwrap().len(), 2, "{filename}");
        assert!(nodes_val["proxy_groups"].get("PROXY").is_some(), "{filename}");
        assert!(
            nodes_val["proxy_groups"].get("AUTO-IPv4-First").is_some(),
            "{filename}"
        );

        let candidates = node_candidates_at(yaml_path.to_str().unwrap(), &fixture.0).unwrap();
        assert_eq!(candidates.tags, ["us-1", "jp-1"], "{filename}");
        let merged = merge_selected_nodes("", &candidates, &[0, 1], MergeMode::Replace).unwrap();
        let merged_val: toml::Value = toml::from_str(&merged.text).unwrap();
        assert_eq!(merged_val["outbounds"].as_array().unwrap().len(), 2, "{filename}");
        assert!(merged_val["proxy_groups"].get("PROXY").is_some(), "{filename}");
        assert!(
            merged_val["proxy_groups"].get("AUTO-IPv4-First").is_some(),
            "{filename}"
        );

        let routing = routing_file_at(yaml_path.to_str().unwrap(), &fixture.0, None).unwrap();
        assert!(routing.text.contains("example.com"), "{filename}");
    }
}

#[test]
fn share_links_support_crlf_bare_cr_batch_warnings_append_and_config_import() {
    let fixture = Fixture::new();
    let link1 = "ss://YWVzLTEyOC1nY206cGFzcw@1.1.1.1:8388#hk-node";
    let bad_vmess = "vmess://invalid_not_base64";
    let link2 = "vless://00000000-0000-4000-8000-000000000001@2.2.2.2:443?security=tls&sni=sni.test#sg-node";

    // Bare `\r` and `\r\n` separated share links in `.txt` & extensionless files.
    let cr_batch = format!("{link1}\r{bad_vmess}\r\n{link2}");
    let txt_path = fixture.write("proxy_links.txt", &cr_batch);
    let current = "socks5_listen='127.0.0.1:1080'\n";
    let imported = import_config(&txt_path, Kind::Core, current).unwrap();
    assert_eq!(imported.core_toml, current);
    let nodes_toml = imported.nodes_toml.expect("expected nodes_toml from share links");
    let nodes_val: toml::Value = toml::from_str(&nodes_toml).unwrap();
    assert_eq!(nodes_val["outbounds"].as_array().unwrap().len(), 2);
    assert!(imported.routing_toml.is_none());
    assert!(!imported.warnings.is_empty());

    // Extensionless nodes_file_at + continuous NodeImport::append.
    let no_ext_path = fixture.write("links_only", &cr_batch);
    let nf = nodes_file_at(no_ext_path.to_str().unwrap(), &fixture.0).unwrap();
    assert!(nf.text.contains("hk-node"));
    assert!(nf.text.contains("sg-node"));
    assert!(!nf.warnings.is_empty());

    let mut base = node_candidates_at(link1, &fixture.0).unwrap();
    let more = node_candidates_at(link2, &fixture.0).unwrap();
    let added = base.append(more).unwrap();
    assert_eq!(added, 1);
    assert_eq!(base.tags, ["hk-node", "sg-node"]);
}

#[test]
fn import_config_auto_migrates_single_subscription_from_legacy_core_toml() {
    let fixture = Fixture::new();
    let legacy = fixture.write(
        "legacy.toml",
        "\
socks5_listen = '127.0.0.1:1080'

[subscriptions.main]
url = 'https://example.com/sub'
managed_nodes = ['node-a']

[[outbounds]]
tag = 'node-a'
kind = 'socks5'
server = '127.0.0.1:2080'
",
    );
    let imported = import_config(&legacy, Kind::Core, "").unwrap();
    let core_val: toml::Value = toml::from_str(&imported.core_toml).unwrap();
    assert!(core_val.get("subscriptions").is_none());
    assert!(core_val.get("node_files").is_none());
    let nodes_toml = imported.nodes_toml.expect("migrated companion nodes_toml");
    let nodes_val: toml::Value = toml::from_str(&nodes_toml).unwrap();
    assert_eq!(
        nodes_val["subscription"]["url"].as_str(),
        Some("https://example.com/sub")
    );
    assert_eq!(nodes_val["outbounds"][0]["tag"].as_str(), Some("node-a"));
}
