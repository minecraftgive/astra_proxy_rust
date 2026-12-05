use astra_convert::{
    convert, convert_bundle, convert_nodes_only, merge_legacy, split_nodes_from_core, Options,
};
use std::{fs, process::Command};

const FIXTURE: &str = include_str!("../../../../configs/mihomo-example.yaml");
fn toml(text: &str) -> toml::Value {
    toml::from_str(text).unwrap()
}

fn routing(text: &str) -> toml::Value {
    toml(text)
}

#[test]
fn native_migration_cli_uses_only_stdio_and_redacts_invalid_input() {
    use std::io::Write;
    use std::process::Stdio;
    let migrate = |kind: &str, text: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_astra-convert"))
            .args(["migrate-config", "--kind", kind, "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let canonical = "# keep\r\nsocks5_listen = '127.0.0.1:1080'";
    let unchanged = migrate("core", canonical);
    assert!(unchanged.status.success() && unchanged.stderr.is_empty());
    assert_eq!(unchanged.stdout, canonical.as_bytes());

    for empty_tun in [
        "tun.auto_interface=true\n",
        "tun.auto_interface=true\ntun.interface='observed'\n",
        "tun.auto_interface=false\ntun.interface='  '\n",
        "tun={auto_interface=true}\n",
        "[tun]\nauto_interface=false\n",
    ] {
        let converted = migrate("core", empty_tun);
        assert!(converted.status.success() && converted.stderr.is_empty());
        let text = String::from_utf8(converted.stdout).unwrap();
        assert!(toml(&text)["tun"].as_table().unwrap().is_empty(), "{text}");
        let model: astra_model::config::proxy::ProxyConfig = toml::from_str(&text).unwrap();
        assert!(model.tun.is_some());
        assert_eq!(migrate("core", &text).stdout, text.as_bytes());
    }

    let old = format!("{canonical}\n[subscription]\nurl='https://example.test/feed' # keep URL\n[tun]\nauto_interface=true\nauto_gateway=true\ninterface='observed'\n");
    assert!(toml::from_str::<astra_model::config::proxy::ProxyConfig>(&old).is_err());
    let converted = migrate("core", &old);
    assert!(converted.status.success() && converted.stderr.is_empty());
    let core = String::from_utf8(converted.stdout).unwrap();
    let model: astra_model::config::proxy::ProxyConfig = toml::from_str(&core).unwrap();
    assert!(model.subscriptions.contains_key("__legacy__"));
    assert_eq!(
        model.proxy_groups["subscription"].subscription.as_deref(),
        Some("__legacy__")
    );
    assert!(core.contains("# keep URL") && !core.contains("observed"));
    assert_eq!(migrate("core", &core).stdout, core.as_bytes());

    let manual_egress = "[tun]\nauto_interface=false\ninterface='Wi-Fi'\nauto_gateway=false\ngateway='192.168.1.1'\ngateway6='fe80::1'\n";
    let converted_manual = migrate("core", manual_egress);
    assert!(converted_manual.status.success() && converted_manual.stderr.is_empty());
    let manual_core = String::from_utf8(converted_manual.stdout).unwrap();
    let manual_model: astra_model::config::proxy::ProxyConfig = toml::from_str(&manual_core).unwrap();
    assert_eq!(
        manual_model.egress.interface,
        astra_model::config::proxy::InterfaceMode::Named("Wi-Fi".into())
    );
    assert_eq!(
        manual_model.egress.gateway,
        astra_model::config::proxy::GatewayMode::Static("192.168.1.1".parse().unwrap())
    );
    assert_eq!(
        manual_model.egress.gateway6,
        astra_model::config::proxy::GatewayMode::Static("fe80::1".parse().unwrap())
    );
    assert_eq!(
        migrate("core", &manual_core).stdout,
        manual_core.as_bytes()
    );

    let old_manager = "[agent]\nid='node' # keep id\nname='old'\n[limits]\nupload_bytes=256\n";
    let converted = migrate("manager", old_manager);
    assert!(converted.status.success() && converted.stderr.is_empty());
    let manager = String::from_utf8(converted.stdout).unwrap();
    assert!(manager.contains("# keep id") && !manager.contains("upload_bytes"));
    assert!(toml(&manager)["agent"].get("name").is_none());
    for (kind, invalid) in [
        ("core", "password='private-marker' invalid"),
        (
            "core",
            "[subscription]\nurl='private-marker'\n[subscriptions.__legacy__]\n",
        ),
        ("manager", "[limits]\nupload_bytes='private-marker'"),
    ] {
        let output = migrate(kind, invalid);
        assert!(!output.status.success() && output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!error.is_empty() && !error.contains("private-marker"));
    }
    let oversized = "#".repeat(astra_model::config::DOCUMENT_LIMIT + 1);
    let output = migrate("core", &oversized);
    assert!(!output.status.success() && output.stdout.is_empty());
}

fn has_warning(warnings: &[String], text: &str) {
    assert!(
        warnings.iter().any(|s| s.contains(text)),
        "missing warning containing {text}: {warnings:#?}"
    );
    assert!(
        !warnings.iter().any(|s| s.starts_with("[第 ")),
        "unexpected line-number prefix in warnings: {warnings:#?}"
    );
}

#[test]
fn geoip_categories_select_dat_and_keep_explicit_database_overrides() {
    let options = Options {
        strict_rules: true,
        ..Default::default()
    };
    let source = "geodata-mode: true\ngeox-url: {geoip: 'https://example.com/geoip.dat', mmdb: 'https://example.com/country.mmdb'}\nrule-providers: {ips: {type: inline, behavior: classical, payload: ['GEOIP,telegram,no-resolve']}}\nrules: ['GEOIP,telegram,DIRECT,no-resolve','RULE-SET,ips,REJECT,no-resolve','MATCH,REJECT']";
    let result = convert(source, &options).unwrap();
    let rules = routing(&result.routing);
    assert_eq!(result.rule_count, 2);
    assert_eq!(
        rules["geoip_url"].as_str(),
        Some("https://example.com/geoip.dat")
    );
    assert_eq!(rules["geoip_database"].as_str(), Some("geoip/geoip.dat"));
    assert_eq!(rules["rules"][0]["value"].as_str(), Some("TELEGRAM"));
    let options = Options {
        geoip_database: Some("custom.mmdb".into()),
        ..options
    };
    let overridden = routing(&convert(source, &options).unwrap().routing);
    assert_eq!(overridden["geoip_database"].as_str(), Some("custom.mmdb"));
    assert!(overridden.get("geoip_url").is_none());
    let source = "rules: ['GEOIP,telegram,DIRECT','MATCH,REJECT']";
    let automatic = routing(&convert(source, &Options::default()).unwrap().routing);
    assert_eq!(
        automatic["geoip_database"].as_str(),
        Some("geoip/geoip.dat")
    );
    assert!(automatic["geoip_url"]
        .as_str()
        .unwrap()
        .ends_with("/geoip.dat"));
    let country = routing(&convert("geox-url: {mmdb: 'https://example.com/country.mmdb'}\nrules: ['GEOIP,CN,DIRECT','MATCH,REJECT']", &Options::default()).unwrap().routing);
    assert_eq!(
        country["geoip_url"].as_str(),
        Some("https://example.com/country.mmdb")
    );
}

#[test]
fn no_resolve_domain_rules_are_kept_in_order_and_in_strict_mode() {
    let source = "rule-providers:\n  sites: {type: inline, behavior: classical, payload: ['DOMAIN,provider.test,no-resolve']}\nrules:\n- DOMAIN,csgo.wmsj.cn,DIRECT,no-resolve\n- DOMAIN-SUFFIX,steamcontent.com,REJECT,no-resolve\n- IP-CIDR,10.0.0.0/8,DIRECT,no-resolve\n- IP-CIDR6,fc00::/7,DIRECT,no-resolve\n- GEOIP,LAN,DIRECT,no-resolve\n- RULE-SET,sites,REJECT,no-resolve\n- MATCH,REJECT\n";
    let options = Options {
        strict_rules: true,
        ..Default::default()
    };
    let flagged = convert(source, &options).unwrap();
    let plain = convert(&source.replace(",no-resolve", ""), &options).unwrap();
    assert_eq!(flagged.rule_count, 6);
    assert!(!flagged.warnings.iter().any(|s| s.contains("跳过规则")));
    let rules = routing(&flagged.routing);
    let plain_rules = routing(&plain.routing);
    assert_eq!(rules["rules"], plain_rules["rules"]);
    assert_eq!(rules["rules"][0]["kind"].as_str(), Some("domain_exact"));
    assert_eq!(rules["rules"][1]["action"].as_str(), Some("block"));
    for suffix in ["resolve", "no-resolve,extra"] {
        let bad = format!("rules: ['DOMAIN,a.test,DIRECT,{suffix}']");
        assert!(convert(&bad, &options).is_err());
        let skipped = convert(&bad, &Options::default()).unwrap();
        has_warning(&skipped.warnings, "跳过规则 1");
    }
}

#[test]
fn skipped_entries_report_clear_section_and_item_warnings() {
    let input = "# 跳过节点 bad: this comment is not the node\n\nproxies:\n  # spacer\n  - name: bad\n    type: ssr\n    server: localhost\n    port: 443\nproxy-groups: [\n  {name: cycle, type: select, proxies: [cycle]},\n  {type: select, proxies: [DIRECT]}\n]\nrule-providers:\n  broken:\n    type: inline\n    behavior: domain\n    format: mrs\n    payload: ['example.com']\ndns: {enable: true}\nrules:\n  # UNSUPPORTED,example.com,DIRECT is just a comment\n  - UNSUPPORTED,example.com,DIRECT\n  - UNSUPPORTED,example.com,DIRECT\n  - 123\n  - DOMAIN,example.com,bad\n  - >-\n    UNKNOWN,example.com,DIRECT\n  - MATCH,DIRECT\n";
    let c = convert(input, &Options::default()).unwrap();
    for message in [
        "跳过节点 bad",
        "跳过代理组 cycle",
        "跳过无名称代理组",
        "规则集 broken 不可转换",
        "跳过规则 1",
        "跳过规则 2",
        "跳过规则 3",
        "跳过规则 4",
        "跳过规则 5",
    ] {
        has_warning(&c.warnings, message);
    }
    let windows = format!("\u{feff}{}", input.replace('\n', "\r\n"));
    let c = convert(&windows, &Options::default()).unwrap();
    has_warning(&c.warnings, "跳过节点 bad");
    has_warning(&c.warnings, "跳过规则 5");
}

#[test]
fn aliases_flow_sequences_and_root_merges_report_item_warnings() {
    let input = "bad: &bad {name: aliased, type: ssr, server: localhost, port: 1}\nbad-rule: &bad-rule 'UNKNOWN,x,DIRECT'\nbase: &base\n  rules:\n    - *bad-rule\n    - *bad-rule\n    - MATCH,DIRECT\n<<: *base\nproxies:\n  - *bad\n";
    let c = convert(input, &Options::default()).unwrap();
    has_warning(&c.warnings, "跳过节点 aliased");
    has_warning(&c.warnings, "跳过规则 1");
    has_warning(&c.warnings, "跳过规则 2");
    let input="base: &base\n  rules: ['UNKNOWN,x,DIRECT']\n<<: *base\nrules: [123, 'UNKNOWN,x,DIRECT', 'MATCH,DIRECT']\n";
    let c = convert(input, &Options::default()).unwrap();
    has_warning(&c.warnings, "跳过规则 1");
    has_warning(&c.warnings, "跳过规则 2");
    let input="sets: &sets\n  bad: {type: inline, format: mrs, behavior: domain, payload: []}\nrule-providers:\n  <<: *sets\nrules: ['MATCH,DIRECT']\n";
    let c = convert(input, &Options::default()).unwrap();
    has_warning(&c.warnings, "规则集 bad 不可转换");
}

#[test]
fn strict_rule_and_provider_errors_identify_failing_items() {
    let options = Options {
        strict_rules: true,
        ..Default::default()
    };
    for (input, expected) in [
        ("# comment\n\nrules:\n  - UNKNOWN,x,DIRECT\n", "rule 1"),
        (
            "rules:\n  - DOMAIN,x,absent\n",
            "规则 1 的策略不存在或不可转换",
        ),
        ("rules: [123]\n", "规则 1 必须为字符串"),
        (
            "rule-providers:\n  bad: {type: inline, behavior: domain, format: mrs}\n",
            "rule-provider bad",
        ),
        (
            "rules:\n  - RULE-SET,absent,DIRECT\n",
            "RULE-SET references missing or unsupported provider: absent",
        ),
    ] {
        let error = convert(input, &options).err().expect("invalid input");
        let message = format!("{error:#}");
        assert!(message.contains(expected), "{message}");
        assert!(!message.contains("[第 "), "{message}");
    }
}

#[test]
fn cli_diagnostics_group_under_one_absolute_source_path_and_keep_lines() {
    use std::{io::Write, process::Stdio};
    let dir = std::env::temp_dir().join(format!("astra-convert-lines-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("中文 file.yaml");
    let input="# comment\nproxies:\n  - {name: bad, type: ssr, server: localhost, port: 1}\nrules: ['MATCH,DIRECT']\n";
    fs::write(&path, input).unwrap();
    let binary = env!("CARGO_BIN_EXE_astra-convert");
    let result = Command::new(binary)
        .current_dir(&dir)
        .arg(path.file_name().unwrap())
        .arg("--include-config")
        .arg("--check")
        .output()
        .unwrap();
    assert!(result.status.success());
    let stderr = String::from_utf8(result.stderr).unwrap();
    let source_label = stderr
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("── "))
        .and_then(|line| line.strip_suffix(" ──"))
        .expect("diagnostics must begin with a source heading");
    let reported = std::path::Path::new(source_label);
    assert!(reported.is_absolute(), "{stderr}");
    // The child's current directory can resolve a system alias such as
    // macOS /tmp -> /private/tmp. Compare file identity, not alias spelling.
    assert_eq!(
        fs::canonicalize(reported).unwrap(),
        fs::canonicalize(&path).unwrap(),
        "{stderr}"
    );
    assert!(stderr.contains("提示: 跳过节点 bad"), "{stderr}");
    assert_eq!(stderr.matches(source_label).count(), 1, "{stderr}");
    assert_eq!(
        stderr
            .lines()
            .filter(|line| line.starts_with("── "))
            .count(),
        1,
        "{stderr}"
    );
    assert!(
        stderr
            .lines()
            .filter(|line| line.starts_with("提示:"))
            .count()
            > 1
    );
    let mut child = Command::new(binary)
        .args(["-", "--include-config", "--check"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    let stderr = String::from_utf8(result.stderr).unwrap();
    assert!(
        stderr.starts_with("── <stdin> ──\n") && stderr.contains("提示: 跳过节点 bad"),
        "{stderr}"
    );
    assert_eq!(stderr.matches("<stdin>").count(), 1, "{stderr}");
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn protocols_transports_and_rules() {
    let c = convert(FIXTURE, &Options::default()).unwrap();
    let p = toml(&c.core);
    let r = routing(&c.routing);
    assert!(p.get("routing").is_none());
    assert_eq!(c.nodes, 7);
    assert_eq!(c.rule_count, 7);
    assert_eq!(p["mixed_listen"].as_str(), Some("127.0.0.1:7890"));
    assert_eq!(r["default_action"].as_str(), Some("proxy:PROXY"));
    assert_eq!(p["proxy_groups"]["Proxy"]["mode"].as_str(), Some("select"));
    assert_eq!(
        p["outbounds"][0]["config"]["tls"]["reality_short_id"].as_str(),
        Some("abcd")
    );
    assert_eq!(
        p["outbounds"][1]["config"]["transport"]["host"].as_str(),
        Some("cdn.example.com")
    );
    assert_eq!(p["outbounds"][5]["server"].as_str(), Some("[::1]:1081"));
    assert_eq!(r["rules"][0]["kind"].as_str(), Some("domain_exact"));
    assert_eq!(r["rules"][5]["value"].as_str(), Some("udp"));
}

#[test]
fn unsupported_nodes_and_policies_do_not_leave_dangling_references() {
    let c = convert("proxies:\n- {name: bad, type: ssr, server: localhost, port: 443}\nrules:\n- DOMAIN,example.com,bad\n- GEOIP,CN,DIRECT\n- MATCH,bad\n", &Options::default()).unwrap();
    assert_eq!(c.nodes, 0);
    assert_eq!(c.rule_count, 1);
    assert_eq!(
        routing(&c.routing)["default_action"].as_str(),
        Some("block")
    );
    assert!(c.warnings.iter().any(|s| s.contains("ssr")));
}

#[test]
fn groups_cycles_and_explicit_selection() {
    let source = "proxy-groups:\n- {name: cycle, type: select, proxies: [cycle]}\n- {name: group, type: url-test, proxies: [cycle, DIRECT, REJECT]}\nrules: [MATCH,group]\n".replace("[MATCH,group]", "['MATCH,group']");
    let c = convert(&source, &Options::default()).unwrap();
    assert_eq!(
        routing(&c.routing)["default_action"].as_str(),
        Some("direct")
    );
    let mut options = Options::default();
    options.selections.insert("group".into(), "REJECT".into());
    let c = convert(&source, &options).unwrap();
    assert_eq!(
        routing(&c.routing)["default_action"].as_str(),
        Some("block")
    );
    options.selections.insert("group".into(), "missing".into());
    assert!(convert(&source, &options).is_err());
}

#[test]
fn yaml_merge_unicode_and_numeric_passwords() {
    let c = convert("base: &b {type: trojan, server: example.com, port: 443, password: 12345}\nproxies:\n- <<: *b\n  name: 香港\nrules: ['MATCH,香港']", &Options::default()).unwrap();
    assert_eq!(
        toml(&c.core)["outbounds"][0]["config"]["password"].as_str(),
        Some("12345")
    );
    assert_eq!(
        routing(&c.routing)["default_action"].as_str(),
        Some("proxy:PROXY")
    );
}

#[test]
fn match_order_and_modes() {
    let source = "rules: ['DST-PORT,443,REJECT', 'MATCH,DIRECT', 'DOMAIN,example.com,REJECT']";
    let c = convert(source, &Options::default()).unwrap();
    assert_eq!(c.rule_count, 1);
    assert_eq!(
        routing(&c.routing)["default_action"].as_str(),
        Some("direct")
    );
    let c = convert(&format!("mode: direct\n{source}"), &Options::default()).unwrap();
    assert_eq!(c.rule_count, 0);
    let c = convert(
        "mode: global\nproxy-groups:\n- {name: GLOBAL, type: select, proxies: [REJECT]}",
        &Options::default(),
    )
    .unwrap();
    assert_eq!(
        routing(&c.routing)["default_action"].as_str(),
        Some("proxy:PROXY")
    );
    assert_eq!(
        toml(&c.core)["proxy_groups"]["GLOBAL"]["members"][0].as_str(),
        Some("REJECT")
    );
}

#[test]
fn malformed_values_duplicates_and_authentication() {
    for source in [
        "[invalid]",
        "proxies: {}",
        "rules: {}",
        "socks-port: 70000",
        "socks-port: 8080\nport: 8080",
        "proxies: [{name: n}, {name: n}]",
        "mode: unknown",
    ] {
        assert!(convert(source, &Options::default()).is_err(), "{source}");
    }
    let c = convert(
        "allow-lan: true\nauthentication: ['user:password']\nsocks-port: 1080",
        &Options::default(),
    )
    .unwrap();
    assert_eq!(
        toml(&c.core)["socks5_listen"].as_str(),
        Some("0.0.0.0:1080")
    );
    assert_eq!(
        toml(&c.core)["authentication"][0].as_str(),
        Some("user:password")
    );
    let c = convert("rules: ['DST-PORT,80-90,DIRECT', 'IP-CIDR,bad,DIRECT', 'NETWORK,icmp,DIRECT', 'DOMAIN,,DIRECT']", &Options::default()).unwrap();
    assert_eq!(c.rule_count, 0);
}

#[test]
fn transport_options_and_http_upstream() {
    for (network, opts, expected) in [
        ("grpc", "grpc-opts: {grpc-service-name: service}", "grpc"),
        ("xhttp", "xhttp-opts: {path: /x, mode: packet-up}", "xhttp"),
        (
            "httpupgrade",
            "http-upgrade-opts: {path: /u}",
            "http_upgrade",
        ),
        (
            "ws",
            "ws-opts: {path: /u, v2ray-http-upgrade: true}",
            "http_upgrade",
        ),
    ] {
        let source = format!("proxies:\n- name: node\n  type: vless\n  server: example.com\n  port: 443\n  uuid: 00000000-0000-0000-0000-000000000001\n  tls: true\n  network: {network}\n  {opts}\n");
        let c = convert(&source, &Options::default()).unwrap();
        assert_eq!(c.nodes, 1);
        assert_eq!(
            toml(&c.core)["outbounds"][0]["config"]["transport"]["kind"].as_str(),
            Some(expected)
        );
    }
    let c = convert("proxies: [{name: upstream, type: http, server: localhost, port: 8080, username: user, password: pass}]", &Options::default()).unwrap();
    assert_eq!(toml(&c.core)["outbounds"][0]["kind"].as_str(), Some("http"));
    let c = convert("proxies: [{name: plugin, type: ss, server: localhost, port: 8080, cipher: aes-128-gcm, password: pass, plugin: obfs}]", &Options::default()).unwrap();
    assert_eq!(c.nodes, 0);
}

#[test]
fn cli_defaults_to_nodes_only_for_files_stdin_and_bound_subscriptions() {
    use std::{io::Write, process::Stdio};
    let dir = std::env::temp_dir().join(format!("astra-convert-nodes-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let input = dir.join("source.yaml");
    fs::write(&input, FIXTURE).unwrap();
    let binary = env!("CARGO_BIN_EXE_astra-convert");
    for mode in ["file", "stdin", "subscription", "full"] {
        let output = dir.join(mode);
        fs::create_dir_all(&output).unwrap();
        let mut command = Command::new(binary);
        command.arg(if mode == "stdin" {
            std::path::Path::new("-")
        } else {
            &input
        });
        command.arg("-o").arg(&output);
        if mode == "subscription" {
            command.args(["--subscribe", "https://example.com/subscription"]);
        } else if mode == "full" {
            command.arg("--include-config");
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        if mode == "stdin" {
            stdin.write_all(FIXTURE.as_bytes()).unwrap();
        }
        drop(stdin);
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(result.stdout.is_empty());
        assert!(!output.join("rule.toml").exists());
        assert!(!output.join("proxy.toml").exists());
        if mode == "full" {
            let core = toml(&fs::read_to_string(output.join("core.toml")).unwrap());
            let nodes_text = fs::read_to_string(output.join("core.nodes.toml")).unwrap();
            let nodes_cfg = astra_model::config::nodes::validate_nodes_text(&nodes_text).unwrap();
            let routing_doc = toml(&fs::read_to_string(output.join("core.routing.toml")).unwrap());
            assert!(core.get("routing").is_none());
            assert!(core.get("outbounds").is_none());
            assert_eq!(nodes_cfg.outbounds.len(), 7);
            assert!(core.get("dns").is_some());
            assert!(core.get("mixed_listen").is_some());
            assert!(core["proxy_groups"].get("Proxy").is_some());
            assert!(!routing_doc["rules"].as_array().unwrap().is_empty());
            fs::remove_file(output.join("core.toml")).unwrap();
            fs::remove_file(output.join("core.nodes.toml")).unwrap();
            fs::remove_file(output.join("core.routing.toml")).unwrap();
        } else if mode == "subscription" {
            assert!(!output.join("core.toml").exists());
            assert!(!output.join("core.routing.toml").exists());
            let nodes_text = fs::read_to_string(output.join("core.nodes.toml")).unwrap();
            let nodes_cfg = astra_model::config::nodes::validate_nodes_text(&nodes_text).unwrap();
            assert_eq!(nodes_cfg.outbounds.len(), 7);
            assert!(nodes_cfg.proxy_groups.is_empty());
            let sub = nodes_cfg.subscription.as_ref().expect("subscription table");
            assert_eq!(sub.url, "https://example.com/subscription");
            assert!(!sub.import_groups);
            assert_eq!(sub.user_agent, "mihomo/1.19.0");
            assert_eq!(sub.managed_nodes.len(), 7);
            fs::remove_file(output.join("core.nodes.toml")).unwrap();
        } else {
            assert!(!output.join("core.toml").exists());
            assert!(!output.join("core.routing.toml").exists());
            let nodes_text = fs::read_to_string(output.join("core.nodes.toml")).unwrap();
            let nodes_cfg = astra_model::config::nodes::validate_nodes_text(&nodes_text).unwrap();
            assert_eq!(nodes_cfg.outbounds.len(), 7);
            assert!(!nodes_text.contains("socks5_listen"));
            assert!(!nodes_text.contains("proxy_groups"));
            fs::remove_file(output.join("core.nodes.toml")).unwrap();
        }
        fs::remove_dir(output).unwrap();
    }
    fs::remove_file(input).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn cli_never_overwrites_and_check_does_not_write() {
    let dir = std::env::temp_dir().join(format!("astra-convert-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let input = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../configs/mihomo-example.yaml"
    );
    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_astra-convert"))
            .arg(input)
            .arg("-o")
            .arg(&dir)
            .args(extra)
            .output()
            .unwrap()
    };
    assert!(run(&["--check"]).status.success());
    assert!(!dir.exists());
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("core.toml"), "original").unwrap();
    assert!(!run(&["--include-config"]).status.success());
    assert_eq!(
        fs::read_to_string(dir.join("core.toml")).unwrap(),
        "original"
    );
    assert!(!dir.join("core.nodes.toml").exists());
    assert!(!dir.join("core.routing.toml").exists());
    fs::remove_file(dir.join("core.toml")).unwrap();

    fs::write(dir.join("core.nodes.toml"), "original-nodes").unwrap();
    assert!(!run(&["--include-config"]).status.success());
    assert!(!dir.join("core.toml").exists());
    assert!(!dir.join("core.routing.toml").exists());
    assert_eq!(
        fs::read_to_string(dir.join("core.nodes.toml")).unwrap(),
        "original-nodes"
    );
    fs::remove_file(dir.join("core.nodes.toml")).unwrap();

    fs::write(dir.join("core.routing.toml"), "original-routing").unwrap();
    assert!(!run(&["--include-config"]).status.success());
    assert!(!dir.join("core.toml").exists());
    assert!(!dir.join("core.nodes.toml").exists());
    assert_eq!(
        fs::read_to_string(dir.join("core.routing.toml")).unwrap(),
        "original-routing"
    );
    fs::remove_file(dir.join("core.routing.toml")).unwrap();

    assert!(run(&["--include-config"]).status.success());
    assert!(!dir.join("rule.toml").exists());
    let original = fs::read(dir.join("core.toml")).unwrap();
    let original_nodes = fs::read(dir.join("core.nodes.toml")).unwrap();
    let original_routing = fs::read(dir.join("core.routing.toml")).unwrap();
    assert!(!run(&["--include-config"]).status.success());
    assert_eq!(fs::read(dir.join("core.toml")).unwrap(), original);
    assert_eq!(fs::read(dir.join("core.nodes.toml")).unwrap(), original_nodes);
    assert_eq!(
        fs::read(dir.join("core.routing.toml")).unwrap(),
        original_routing
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in ["core.toml", "core.nodes.toml", "core.routing.toml"] {
            assert_eq!(
                fs::metadata(dir.join(file)).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rule_providers_geoip_and_processes_are_translated_in_source_order() {
    let source="rule-providers:\n  local: {type: file, behavior: domain, path: lists/local.yaml}\n  web: {type: http, behavior: ipcidr, format: text, url: 'https://example.com/ip.txt', interval: 600}\n  inline: {type: inline, behavior: classical, payload: ['DOMAIN-KEYWORD,ads','GEOIP,LAN']}\nrules:\n- PROCESS-NAME,browser.exe,DIRECT\n- RULE-SET,local,REJECT\n- RULE-SET,web,DIRECT,no-resolve\n- RULE-SET,inline,REJECT\n- GEOIP,CN,DIRECT,no-resolve\n- MATCH,REJECT\n";
    let options = Options {
        base_dir: std::env::current_dir().unwrap(),
        ..Default::default()
    };
    let result = convert(source, &options).unwrap();
    let rules = routing(&result.routing);
    assert_eq!(result.rule_count, 5);
    assert_eq!(rules["rules"][0]["kind"].as_str(), Some("process_name"));
    assert_eq!(rules["rules"][1]["kind"].as_str(), Some("rule_set"));
    assert_eq!(rules["rules"][4]["value"].as_str(), Some("CN"));
    assert!(
        std::path::Path::new(rules["rule_sets"]["local"]["path"].as_str().unwrap()).is_absolute()
    );
    assert_eq!(
        rules["rule_sets"]["web"]["interval"].as_integer(),
        Some(600)
    );
    assert_eq!(
        rules["rule_sets"]["inline"]["payload"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(rules["direct_local"].as_bool(), Some(false));
}
#[test]
fn unsupported_or_missing_referenced_providers_never_leave_a_dangling_rule() {
    for source in ["rules: ['RULE-SET,missing,DIRECT']", "rule-providers: {a: {type: inline, behavior: domain, format: mrs, payload: ['a.test']}}\nrules: ['RULE-SET,a,DIRECT']"] {
        assert!(convert(source,&Options::default()).is_err());
    }
    let options = Options {
        strict_rules: true,
        ..Default::default()
    };
    assert!(convert("rules: ['MATCH,missing-policy']", &options).is_err());
    assert!(convert("rules: ['SRC-PORT,80,DIRECT','MATCH,DIRECT']", &options).is_err());
}

#[test]
fn geosite_rules_and_classical_providers_keep_resources_selectors_and_order() {
    let source="geox-url: {geosite: 'https://example.com/geosite.dat'}\nrule-providers:\n  sites: {type: inline, behavior: classical, payload: ['GEOSITE,google@!cn']}\nrules: ['DOMAIN,first.test,DIRECT','GEOSITE,cn,DIRECT','RULE-SET,sites,REJECT','MATCH,REJECT']";
    let result = convert(source, &Options::default()).unwrap();
    let rules = routing(&result.routing);
    assert_eq!(rules["rules"][1]["kind"].as_str(), Some("geosite"));
    assert_eq!(rules["rules"][1]["value"].as_str(), Some("cn"));
    assert_eq!(
        rules["geosite_url"].as_str(),
        Some("https://example.com/geosite.dat")
    );
    assert_eq!(
        rules["geosite_database"].as_str(),
        Some("geosite/geosite.dat")
    );
    assert_eq!(
        rules["rule_sets"]["sites"]["payload"][0].as_str(),
        Some("GEOSITE,google@!cn")
    );
    let options = Options {
        geosite_database: Some("local.dat".into()),
        ..Default::default()
    };
    assert!(routing(&convert(source, &options).unwrap().routing)
        .get("geosite_url")
        .is_none());
    assert!(convert(
        "rules: ['GEOSITE,google@,DIRECT']",
        &Options {
            strict_rules: true,
            ..Default::default()
        }
    )
    .is_err());
}

#[test]
fn cli_defaults_to_yaml_directory_and_stdin_to_working_directory() {
    use std::{
        io::Write,
        process::Stdio,
        time::{SystemTime, UNIX_EPOCH},
    };
    let dir = std::env::temp_dir().join(format!(
        "astra-convert-output-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let source = dir.join("配置");
    let work = dir.join("work");
    let explicit = work.join("explicit");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&work).unwrap();
    let input = source.join("sample.yaml");
    fs::write(&input, "rules: ['MATCH,DIRECT']\n").unwrap();
    let binary = env!("CARGO_BIN_EXE_astra-convert");
    let clear = |path: &std::path::Path| {
        fs::remove_file(path.join("core.nodes.toml")).unwrap();
        assert!(!path.join("core.toml").exists());
        assert!(!path.join("rule.toml").exists());
        assert!(!path.join("proxy.toml").exists());
    };
    let result = Command::new(binary)
        .current_dir(&work)
        .arg(&input)
        .arg("--check")
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(!source.join("core.nodes.toml").exists());
    for (cwd, input_arg) in [
        (&work, std::path::PathBuf::from("../配置/sample.yaml")),
        (&work, input.clone()),
        (&source, std::path::PathBuf::from("sample.yaml")),
    ] {
        let result = Command::new(binary)
            .current_dir(cwd)
            .arg(input_arg)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(source.join("core.nodes.toml").exists());
        assert!(!source.join("core.toml").exists());
        assert!(!source.join("rule.toml").exists());
        assert!(!work.join("core.nodes.toml").exists() && !work.join("converted").exists());
        clear(&source);
    }
    let result = Command::new(binary)
        .current_dir(&work)
        .arg(&input)
        .args(["-o", "explicit"])
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(explicit.join("core.nodes.toml").exists());
    assert!(!source.join("core.nodes.toml").exists());
    let mut child = Command::new(binary)
        .current_dir(&work)
        .arg("-")
        .arg("--base-dir")
        .arg(&source)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"rules: ['MATCH,DIRECT']\n")
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(work.join("core.nodes.toml").exists());
    assert!(!source.join("core.nodes.toml").exists());
    clear(&work);
    clear(&explicit);
    fs::remove_dir(explicit).unwrap();
    fs::remove_file(input).unwrap();
    fs::remove_dir(source).unwrap();
    fs::remove_dir(work).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn select_and_url_test_groups_preserve_members_nesting_and_explicit_choice() {
    let source = "proxies: [{name: a, type: socks5, server: localhost, port: 1081}, {name: b, type: http, server: localhost, port: 1082}]\nproxy-groups:\n- {name: speed, type: url-test, proxies: [a,b], url: 'http://example.test/204', interval: 60, tolerance: 25}\n- {name: choose, type: select, proxies: [speed, DIRECT]}\nrules: ['MATCH,choose']";
    let converted = convert(source, &Options::default()).unwrap();
    let core = toml(&converted.core);
    assert_eq!(
        routing(&converted.routing)["default_action"].as_str(),
        Some("proxy:PROXY")
    );
    let groups: std::collections::BTreeMap<String, astra_model::groups::Group> =
        core["proxy_groups"].clone().try_into().unwrap();
    astra_model::groups::validate(
        &groups,
        &std::collections::HashSet::from(["a".into(), "b".into()]),
    )
    .unwrap();
    assert_eq!(groups["speed"].mode, astra_model::groups::Mode::Auto);
    assert_eq!(groups["speed"].interval, 60);
    assert_eq!(groups["speed"].tolerance_ms, 25);
    assert_eq!(groups["choose"].members, ["speed", "DIRECT"]);
    assert!(core["proxy_groups"]["choose"]
        .get("disconnect_on_manual")
        .is_none());
    assert!(core["proxy_groups"]["choose"].get("timeout_ms").is_none());
    assert_eq!(
        groups["choose"].timeout_ms,
        astra_model::groups::Group::default().timeout_ms
    );
    let mut options = Options::default();
    options.selections.insert("speed".into(), "b".into());
    let converted = convert(source, &options).unwrap();
    assert_eq!(
        toml(&converted.core)["proxy_groups"]["speed"]["mode"].as_str(),
        Some("select")
    );
    assert_eq!(
        toml(&converted.core)["proxy_groups"]["speed"]["selected"].as_str(),
        Some("b")
    );
}

#[test]
fn group_limits_apply_to_the_whole_converted_configuration() {
    let mut source = String::from("proxy-groups:\n");
    for i in 0..129 {
        source.push_str(&format!(
            "- {{name: group{i}, type: select, proxies: [DIRECT]}}\n"
        ));
    }
    assert!(convert(&source, &Options::default()).is_err());
}

#[test]
fn every_proxy_action_uses_default_proxy_while_direct_block_and_order_remain() {
    let source="proxies: [{name: a, type: socks5, server: localhost, port: 1081}, {name: b, type: socks5, server: localhost, port: 1082}]\nproxy-groups: [{name: speed, type: url-test, proxies: [a,b]}]\nrule-providers: {domains: {type: inline, behavior: domain, payload: ['+.example.test']}}\nrules: ['DOMAIN,a.test,a','DOMAIN,b.test,speed','RULE-SET,domains,b','DOMAIN,local.test,DIRECT','DOMAIN,blocked.test,REJECT','MATCH,speed']";
    let converted = convert(source, &Options::default()).unwrap();
    let core = toml(&converted.core);
    let rules = toml(&converted.routing);
    assert_eq!(rules["default_action"].as_str(), Some("proxy:PROXY"));
    let entries = rules["rules"].as_array().unwrap();
    assert_eq!(entries.len(), 5);
    for rule in &entries[..3] {
        assert_eq!(rule["action"].as_str(), Some("proxy:PROXY"));
    }
    assert_eq!(entries[3]["action"].as_str(), Some("direct"));
    assert_eq!(entries[4]["action"].as_str(), Some("block"));
    assert_eq!(entries[2]["kind"].as_str(), Some("rule_set"));
    assert_eq!(
        core["proxy_groups"]["PROXY"]["include_all"].as_bool(),
        Some(true)
    );
    assert!(core["proxy_groups"]["PROXY"]["members"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(core["proxy_groups"]["speed"]["mode"].as_str(), Some("auto"));
}
#[test]
fn mihomo_dynamic_node_filters_survive_conversion() {
    let converted=convert("proxies: [{name: JP-a, type: socks5, server: localhost, port: 1081}]\nproxy-groups: [{name: region, type: select, include-all-proxies: true, filter: '^JP-', exclude-filter: 'expired'}]\nrules: ['MATCH,region']",&Options::default()).unwrap();
    let groups: std::collections::BTreeMap<String, astra_model::groups::Group> =
        toml(&converted.core)["proxy_groups"]
            .clone()
            .try_into()
            .unwrap();
    let expanded =
        astra_model::groups::expand(&groups, &std::collections::HashSet::from(["JP-a".into()]))
            .unwrap();
    assert_eq!(expanded["region"].members, ["JP-a"]);
}

#[test]
fn mixed_authenticated_lan_and_new_group_modes_are_preserved() {
    let converted = convert("mixed-port: 7890\nallow-lan: true\nauthentication: ['user:password']\nlan-allowed-ips: ['192.0.2.0/24']\nlan-disallowed-ips: ['192.0.2.10/32']\nskip-auth-prefixes: ['127.0.0.1/32']\nproxy-groups:\n  - name: Backup\n    type: fallback\n    proxies: [DIRECT]\n  - name: Balance\n    type: load-balance\n    strategy: round-robin\n    proxies: [DIRECT]\n", &Options::default()).unwrap();
    let core = toml(&converted.core);
    assert_eq!(core["mixed_listen"].as_str(), Some("0.0.0.0:7890"));
    assert!(core.get("allow_lan").is_none());
    assert_eq!(core["authentication"][0].as_str(), Some("user:password"));
    assert_eq!(core["lan_allowed_ips"][0].as_str(), Some("192.0.2.0/24"));
    assert_eq!(
        core["lan_disallowed_ips"][0].as_str(),
        Some("192.0.2.10/32")
    );
    assert_eq!(core["skip_auth_prefixes"][0].as_str(), Some("127.0.0.1/32"));
    assert_eq!(
        core["proxy_groups"]["Backup"]["mode"].as_str(),
        Some("fallback")
    );
    assert_eq!(
        core["proxy_groups"]["Balance"]["mode"].as_str(),
        Some("load_balance")
    );
    assert!(convert("lan-allowed-ips: ['invalid']", &Options::default()).is_err());
}

#[test]
fn chains_preserve_front_references_and_relay_order() {
    let converted = convert("mixed-port: 7890\nproxies:\n  - {name: entry, type: socks5, server: 127.0.0.1, port: 1081}\n  - {name: exit, type: socks5, server: 127.0.0.1, port: 1082, dialer-proxy: entry}\nproxy-groups:\n  - {name: chain, type: relay, proxies: [entry, exit]}\nrules: [MATCH,chain]\n", &Options::default()).unwrap();
    let core = toml(&converted.core);
    assert_eq!(core["outbounds"][1]["dialer_proxy"].as_str(), Some("entry"));
    assert_eq!(
        core["proxy_groups"]["chain"]["mode"].as_str(),
        Some("relay")
    );
    assert_eq!(
        core["proxy_groups"]["chain"]["members"][0].as_str(),
        Some("entry")
    );
    assert!(astra_convert::share::export_node(&core["outbounds"][1]).is_err());
}

#[test]
fn chain_import_rejects_unknown_front_instead_of_discarding_it() {
    assert!(convert("mixed-port: 7890\nproxies: [{name: exit, type: socks5, server: 127.0.0.1, port: 1082, dialer-proxy: missing}]\n", &Options::default()).is_err());
}

#[test]
fn merge_legacy_preserves_comments_moves_routing_and_strips_ipc_fields() {
    let legacy_proxy = r#"# proxy top comment
rule_socket = "/tmp/legacy-rule.sock"
rule_file = "configs/rule.toml"
ipc_connections = 8
decision_timeout_ms = 2000
mixed_listen = "127.0.0.1:7890" # inline listen comment

[tun]
auto_interface = true
interface = "last observed adapter"

[dns]
enable = true
listen = ["127.0.0.1:1053"]

[[outbounds]]
tag = "node"
kind = "socks5"
server = "127.0.0.1:1081"
"#;
    let legacy_rule = r#"# rule header comment
auto_start = true
socket = "/tmp/legacy-rule.sock"
watch_config = true
default_action = "proxy:node"
direct_local = true

[rule_sets.ads]
behavior = "domain"
payload = ["ads.example"]

[[rules]]
# rule entry comment
kind = "rule_set"
value = "ads"
action = "block"
"#;

    let (core_out, routing_out) = merge_legacy(legacy_proxy, legacy_rule).unwrap();
    assert!(core_out.contains("# proxy top comment"));
    assert!(core_out.contains("# inline listen comment"));
    assert!(!core_out.contains("# rule header comment"));
    assert!(routing_out.contains("# rule header comment"));
    assert!(routing_out.contains("# rule entry comment"));

    let parsed: astra_model::config::proxy::ProxyConfig = ::toml::from_str(&core_out).unwrap();
    let routing: astra_model::config::routing::RoutingConfig =
        ::toml::from_str(&routing_out).unwrap();
    parsed.validate_with_routing(Some(&routing)).unwrap();
    assert!(parsed.watch_config);
    assert_eq!(routing.default_action, "proxy:node");
    assert!(routing.direct_local);
    assert_eq!(routing.rules.len(), 1);
    assert_eq!(routing.rules[0].kind, "rule_set");
    assert_eq!(routing.rules[0].value, "ads");
    assert!(routing.rule_sets.contains_key("ads"));

    let raw_core = toml(&core_out);
    assert!(raw_core["tun"].get("auto_interface").is_none());
    assert!(raw_core["tun"].get("interface").is_none());
    for removed in [
        "rule_socket",
        "rule_file",
        "ipc_connections",
        "decision_timeout_ms",
        "routing",
    ] {
        assert!(
            raw_core.get(removed).is_none(),
            "expected {removed} stripped"
        );
    }
    let raw_routing = toml(&routing_out);
    for removed in ["socket", "auto_start", "watch_config"] {
        assert!(
            raw_routing.get(removed).is_none(),
            "expected routing.{removed} stripped"
        );
    }

    // Invalid proxy:TAG in migrated routing fails structural validation.
    let bad_rule = legacy_rule.replace("proxy:node", "proxy:missing");
    assert!(merge_legacy(legacy_proxy, &bad_rule).is_err());
    // Refuses proxy.toml that already contains [routing].
    let with_inline = format!("{legacy_proxy}\n[routing]\ndefault_action = 'direct'\n");
    assert!(merge_legacy(&with_inline, legacy_rule).is_err());

    // Legacy standalone=true strips standalone fields and sets default_action on routing.
    let standalone_proxy = r#"# standalone comment
standalone = true
standalone_outbound = "node"
mixed_listen = "127.0.0.1:7890"
[[outbounds]]
tag = "node"
kind = "socks5"
server = "127.0.0.1:1081"
"#;
    let (core_s, routing_s) =
        merge_legacy(standalone_proxy, "default_action = 'direct'\n").unwrap();
    assert!(toml(&core_s).get("standalone").is_none());
    assert!(toml(&core_s).get("standalone_outbound").is_none());
    assert_eq!(
        toml(&routing_s)["default_action"].as_str(),
        Some("proxy:node")
    );

    let empty_outbounds_standalone = r#"standalone = true
[dns]
enable = true
listen = ["127.0.0.1:1053"]
"#;
    let (core_d, routing_d) = merge_legacy(empty_outbounds_standalone, "").unwrap();
    assert!(toml(&core_d).get("standalone").is_none());
    assert_eq!(toml(&routing_d)["default_action"].as_str(), Some("direct"));
}

#[test]
fn cli_merge_legacy_writes_valid_core_and_routing_toml_and_honors_check_and_no_overwrite() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("astra-merge-legacy-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let proxy_path = dir.join("proxy.toml");
    let rule_path = dir.join("rule.toml");
    let out_path = dir.join("core.toml");
    let routing_out_path = dir.join("core.routing.toml");
    fs::write(
        &proxy_path,
        "rule_socket = '/tmp/legacy-rule.sock'\nsocks5_listen = '127.0.0.1:1080'\n[[outbounds]]\ntag = 'node'\nkind = 'socks5'\nserver = '127.0.0.1:1081'\n",
    )
    .unwrap();
    fs::write(
        &rule_path,
        "socket = '/tmp/legacy-rule.sock'\ndefault_action = 'proxy:node'\n[[rules]]\nkind = 'domain_exact'\nvalue = 'example.com'\naction = 'direct'\n",
    )
    .unwrap();

    let binary = env!("CARGO_BIN_EXE_astra-convert");
    let check_res = Command::new(binary)
        .arg("merge-legacy")
        .arg(&proxy_path)
        .arg(&rule_path)
        .arg("--check")
        .output()
        .unwrap();
    assert!(
        check_res.status.success(),
        "{}",
        String::from_utf8_lossy(&check_res.stderr)
    );
    assert!(!out_path.exists());
    assert!(!routing_out_path.exists());

    let write_res = Command::new(binary)
        .arg("merge-legacy")
        .arg(&proxy_path)
        .arg(&rule_path)
        .arg("-o")
        .arg(&out_path)
        .output()
        .unwrap();
    assert!(
        write_res.status.success(),
        "{}",
        String::from_utf8_lossy(&write_res.stderr)
    );
    let core_out = fs::read_to_string(&out_path).unwrap();
    let routing_out = fs::read_to_string(&routing_out_path).unwrap();
    let parsed: astra_model::config::proxy::ProxyConfig = ::toml::from_str(&core_out).unwrap();
    let routing: astra_model::config::routing::RoutingConfig =
        ::toml::from_str(&routing_out).unwrap();
    parsed.validate_with_routing(Some(&routing)).unwrap();

    // Must not overwrite existing output files (neither core nor routing).
    assert!(!Command::new(binary)
        .arg("merge-legacy")
        .arg(&proxy_path)
        .arg(&rule_path)
        .arg("-o")
        .arg(&out_path)
        .output()
        .unwrap()
        .status
        .success());

    // If only the routing file exists, writing must fail and remove any newly created core file.
    let partial_out = dir.join("partial.toml");
    let partial_routing = dir.join("partial.routing.toml");
    fs::write(&partial_routing, "keep-routing").unwrap();
    assert!(!Command::new(binary)
        .arg("migrate-legacy")
        .arg(&proxy_path)
        .arg(&rule_path)
        .arg("-o")
        .arg(&partial_out)
        .output()
        .unwrap()
        .status
        .success());
    assert!(!partial_out.exists());
    assert_eq!(
        fs::read_to_string(&partial_routing).unwrap(),
        "keep-routing"
    );

    // Alias migrate-legacy works as expected.
    let alias_out = dir.join("migrated.toml");
    let alias_routing = dir.join("migrated.routing.toml");
    let alias_res = Command::new(binary)
        .arg("migrate-legacy")
        .arg(&proxy_path)
        .arg(&rule_path)
        .arg("-o")
        .arg(&alias_out)
        .output()
        .unwrap();
    assert!(
        alias_res.status.success(),
        "{}",
        String::from_utf8_lossy(&alias_res.stderr)
    );
    assert!(alias_out.is_file() && alias_routing.is_file());

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn convert_bundle_and_nodes_only_library_apis_produce_clean_split_documents() {
    let bundle = convert_bundle(FIXTURE, &Options::default()).unwrap();
    let core: astra_model::config::proxy::ProxyConfig = ::toml::from_str(&bundle.core_toml).unwrap();
    assert!(core.outbounds.is_empty(), "core_toml must not embed inline outbounds");
    assert!(!core.proxy_groups.is_empty());
    let nodes_cfg = astra_model::config::nodes::validate_nodes_text(&bundle.nodes_toml).unwrap();
    assert_eq!(nodes_cfg.outbounds.len(), 7);
    let routing_cfg: astra_model::config::routing::RoutingConfig =
        ::toml::from_str(&bundle.routing_toml).unwrap();
    let sourced: Vec<_> = nodes_cfg
        .outbounds
        .iter()
        .map(|outbound| astra_model::config::SourcedOutbound {
            outbound,
            source_label: "core.nodes.toml",
        })
        .collect();
    core.validate_resolved_with_routing(&sourced, Some(&routing_cfg))
        .unwrap();

    // Nodes-only library conversion emits clean NodesConfig without synthetic socks5_listen.
    let no_listeners = "proxies:\n  - {name: edge, type: socks5, server: 127.0.0.1, port: 1081}\nproxy-groups: invalid\nrules: invalid\n";
    let nodes_only = convert_nodes_only(no_listeners, &Options::default()).unwrap();
    assert_eq!(nodes_only.nodes, 1);
    assert!(!nodes_only.nodes_toml.contains("socks5_listen"));
    assert!(!nodes_only.nodes_toml.contains("proxy_groups"));
    let parsed_nodes =
        astra_model::config::nodes::validate_nodes_text(&nodes_only.nodes_toml).unwrap();
    assert_eq!(parsed_nodes.outbounds[0].tag(), "edge");
}

#[test]
fn split_nodes_preserves_comments_and_cli_is_non_destructive_by_default() {
    let original = r#"# top header comment
socks5_listen = "127.0.0.1:1080" # inline listen comment

# node comment
[[outbounds]]
tag = "edge"
kind = "socks5"
server = "127.0.0.1:1081" # inline node comment

# group comment
[proxy_groups.PROXY]
mode = "select"
include_all = true
"#;
    let split = split_nodes_from_core(original).unwrap();
    assert_eq!(split.extracted, 1);
    assert!(split.core_toml.contains("# top header comment"));
    assert!(split.core_toml.contains("# inline listen comment"));
    assert!(split.core_toml.contains("# group comment"));
    assert!(!split.core_toml.contains("[[outbounds]]"));
    assert!(split.nodes_toml.contains("# node comment"));
    assert!(split.nodes_toml.contains("# inline node comment"));
    let nodes_cfg = astra_model::config::nodes::validate_nodes_text(&split.nodes_toml).unwrap();
    assert_eq!(nodes_cfg.outbounds.len(), 1);
    let core_cfg: astra_model::config::proxy::ProxyConfig =
        ::toml::from_str(&split.core_toml).unwrap();
    let sourced = [astra_model::config::SourcedOutbound {
        outbound: &nodes_cfg.outbounds[0],
        source_label: "core.nodes.toml",
    }];
    core_cfg.validate_resolved(&sourced).unwrap();

    // CLI split-nodes behavior
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("astra-split-nodes-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let core_path = dir.join("profile.toml");
    let custom_nodes = dir.join("custom.nodes.toml");
    let companion_nodes = dir.join("profile.nodes.toml");
    fs::write(&core_path, original).unwrap();

    let binary = env!("CARGO_BIN_EXE_astra-convert");
    // 1. Default: prints nodes to stdout, does NOT modify core_path or write files.
    let stdout_res = Command::new(binary)
        .arg("split-nodes")
        .arg(&core_path)
        .output()
        .unwrap();
    assert!(stdout_res.status.success());
    let stdout_text = String::from_utf8(stdout_res.stdout).unwrap();
    assert_eq!(
        astra_model::config::nodes::validate_nodes_text(&stdout_text)
            .unwrap()
            .outbounds
            .len(),
        1
    );
    assert_eq!(fs::read_to_string(&core_path).unwrap(), original);
    assert!(!companion_nodes.exists());

    // 2. --output-nodes without --in-place: writes custom file, keeps core_path untouched.
    let out_res = Command::new(binary)
        .args(["split-nodes"])
        .arg(&core_path)
        .arg("--output-nodes")
        .arg(&custom_nodes)
        .output()
        .unwrap();
    assert!(out_res.status.success());
    assert!(custom_nodes.is_file());
    assert_eq!(fs::read_to_string(&core_path).unwrap(), original);
    assert!(!Command::new(binary)
        .args(["split-nodes"])
        .arg(&core_path)
        .arg("--output-nodes")
        .arg(&custom_nodes)
        .output()
        .unwrap()
        .status
        .success());

    // 3. --in-place: writes companion profile.nodes.toml and updates profile.toml cleanly.
    let inplace_res = Command::new(binary)
        .args(["split-nodes"])
        .arg(&core_path)
        .arg("--in-place")
        .output()
        .unwrap();
    assert!(
        inplace_res.status.success(),
        "{}",
        String::from_utf8_lossy(&inplace_res.stderr)
    );
    assert!(companion_nodes.is_file());
    let updated_core = fs::read_to_string(&core_path).unwrap();
    assert!(!updated_core.contains("[[outbounds]]"));
    assert!(updated_core.contains("# top header comment"));
    assert!(updated_core.contains("# group comment"));

    // 4. --in-place again when no inline outbounds remain: leaves profile.toml untouched.
    let noop_res = Command::new(binary)
        .args(["split-nodes"])
        .arg(&core_path)
        .arg("--in-place")
        .output()
        .unwrap();
    assert!(noop_res.status.success());
    assert_eq!(fs::read_to_string(&core_path).unwrap(), updated_core);

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn repository_example_configs_validate_against_astra_model() {
    use astra_model::config::{
        nodes::validate_nodes_text, proxy::ProxyConfig, routing::RoutingConfig, SourcedOutbound,
    };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let shared_nodes_text =
        fs::read_to_string(root.join("configs/nodes/shared.example.toml")).unwrap();
    let shared_nodes = validate_nodes_text(&shared_nodes_text).unwrap();
    assert!((1..=2).contains(&shared_nodes.outbounds.len()));

    // Validate split example bundles (example_core.toml + configs/client.example.toml)
    for (core_rel, nodes_rel, routing_rel, expected_nodes) in [
        (
            "example_core.toml",
            "example_core.nodes.toml",
            "example_core.routing.toml",
            70,
        ),
        (
            "configs/client.example.toml",
            "configs/client.example.nodes.toml",
            "configs/client.example.routing.toml",
            70,
        ),
    ] {
        let core_text = fs::read_to_string(root.join(core_rel)).unwrap();
        let nodes_text = fs::read_to_string(root.join(nodes_rel)).unwrap();
        let routing_text = fs::read_to_string(root.join(routing_rel)).unwrap();

        let core: ProxyConfig = ::toml::from_str(&core_text).unwrap();
        assert!(core.outbounds.is_empty(), "{core_rel} should not have inline outbounds");
        let nodes = validate_nodes_text(&nodes_text).unwrap();
        assert_eq!(nodes.outbounds.len(), expected_nodes, "{nodes_rel}");
        let routing: RoutingConfig = ::toml::from_str(&routing_text).unwrap();
        let sourced: Vec<_> = nodes
            .outbounds
            .iter()
            .map(|outbound| SourcedOutbound {
                outbound,
                source_label: nodes_rel,
            })
            .collect();
        core.validate_resolved_with_routing(&sourced, Some(&routing))
            .unwrap();

        // Also verify combining with shared.example.toml has no tag collisions.
        let combined: Vec<_> = sourced
            .into_iter()
            .chain(shared_nodes.outbounds.iter().map(|outbound| SourcedOutbound {
                outbound,
                source_label: "configs/nodes/shared.example.toml",
            }))
            .collect();
        core.validate_resolved_with_routing(&combined, Some(&routing))
            .unwrap();
    }

    // Validate inline 1-node examples remain self-contained and valid.
    for (core_rel, routing_rel) in [
        ("configs/native.toml", Some("configs/native.routing.toml")),
        ("configs/tuic.toml", Some("configs/tuic.routing.toml")),
        ("configs/modes.toml", Some("configs/modes.routing.toml")),
        ("configs/windows.toml", Some("configs/windows.routing.toml")),
        (
            "configs/client/server-reality.example.toml",
            Some("configs/client/server-reality.example.routing.toml"),
        ),
    ] {
        let core_text = fs::read_to_string(root.join(core_rel)).unwrap();
        let core: ProxyConfig = ::toml::from_str(&core_text).unwrap();
        assert!(
            !core.outbounds.is_empty(),
            "{core_rel} should keep inline outbounds intact"
        );
        let routing = routing_rel.map(|rel| {
            let text = fs::read_to_string(root.join(rel)).unwrap();
            ::toml::from_str::<RoutingConfig>(&text).unwrap()
        });
        core.validate_with_routing(routing.as_ref()).unwrap();
    }
}

#[test]
fn convert_node_group_file_extracts_clash_proxies_and_proxy_groups_and_cli_ignores_extension() {
    let clash_yaml = r#"
mixed-port: 7890
allow-lan: false
mode: rule
proxies:
  - name: "My-Server-REALITY"
    type: vless
    server: 43.128.224.194
    port: 24443
    uuid: "f8a41755-2261-4a31-b9e3-f4a71f188696"
    network: tcp
    tls: true
    flow: xtls-rprx-vision
    servername: www.microsoft.com
    client-fingerprint: chrome
    reality-opts:
      public-key: "o_ldxcij128KHMpKT7hQU9p1KVlaJ_mdQNqpIPB2RCU"
      short-id: "c7125020"
  - name: "My-Server-REALITY-IPv6"
    type: vless
    server: 240d:c000:f06f:8d00:1e10:5c0:a072:0
    port: 24443
    uuid: "f8a41755-2261-4a31-b9e3-f4a71f188696"
    network: tcp
    tls: true
    flow: xtls-rprx-vision
    servername: www.microsoft.com
    client-fingerprint: chrome
    reality-opts:
      public-key: "o_ldxcij128KHMpKT7hQU9p1KVlaJ_mdQNqpIPB2RCU"
      short-id: "c7125020"
proxy-groups:
  - name: "PROXY"
    type: select
    proxies:
      - "AUTO-IPv4-First"
      - "My-Server-REALITY"
      - "My-Server-REALITY-IPv6"
  - name: "AUTO-IPv4-First"
    type: fallback
    proxies:
      - "My-Server-REALITY"
      - "My-Server-REALITY-IPv6"
    url: https://www.gstatic.com/generate_204
    interval: 60
    lazy: false
rules:
  - IP-CIDR,0.0.0.0/8,DIRECT,no-resolve
  - MATCH,PROXY
"#;

    let converted = astra_convert::convert_node_group_file(clash_yaml, &Options::default()).unwrap();
    assert_eq!(converted.nodes, 2);
    let parsed = astra_model::config::nodes::validate_nodes_text(&converted.nodes_toml).unwrap();
    assert_eq!(parsed.outbounds.len(), 2);
    assert_eq!(parsed.proxy_groups.len(), 2);
    assert_eq!(
        parsed.proxy_groups["PROXY"].members,
        ["AUTO-IPv4-First", "My-Server-REALITY", "My-Server-REALITY-IPv6"]
    );
    assert_eq!(
        parsed.proxy_groups["AUTO-IPv4-First"].mode,
        astra_model::groups::Mode::Fallback
    );
    assert_eq!(parsed.proxy_groups["AUTO-IPv4-First"].interval, 60);
    assert!(!parsed.proxy_groups.contains_key("DIRECT"));
    assert!(!parsed.proxy_groups.contains_key("REJECT"));

    // Duplicate & reserved node names in extract_nodes_from_yaml / convert_nodes_only are disambiguated.
    let dup_yaml = r#"
proxies:
  - {name: "PROXY", type: socks5, server: 127.0.0.1, port: 1081}
  - {name: "HK", type: socks5, server: 127.0.0.1, port: 1082}
  - {name: "HK", type: socks5, server: 127.0.0.1, port: 1083}
"#;
    let dup_nodes = convert_nodes_only(dup_yaml, &Options::default()).unwrap();
    assert_eq!(dup_nodes.nodes, 3);
    let dup_parsed = astra_model::config::nodes::validate_nodes_text(&dup_nodes.nodes_toml).unwrap();
    let tags: Vec<&str> = dup_parsed.outbounds.iter().map(|o| o.tag()).collect();
    assert_eq!(tags, ["PROXY-2", "HK", "HK-2"]);

    // CLI --include-config --subscribe emits core.toml referencing core.primary.nodes.toml,
    // and accepts extensionless / space-in-filename YAML files.
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("astra-node-group-cli-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let input_path = dir.join("clash-verge ");
    let out_dir = dir.join("out");
    fs::write(&input_path, clash_yaml).unwrap();
    let res = Command::new(env!("CARGO_BIN_EXE_astra-convert"))
        .arg(&input_path)
        .args(["--include-config", "--subscribe", "https://example.com/sub", "-o"])
        .arg(&out_dir)
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
    let core_text = fs::read_to_string(out_dir.join("core.toml")).unwrap();
    let sub_nodes_text = fs::read_to_string(out_dir.join("core.primary.nodes.toml")).unwrap();
    let routing_text = fs::read_to_string(out_dir.join("core.routing.toml")).unwrap();
    let core_cfg: astra_model::config::proxy::ProxyConfig = ::toml::from_str(&core_text).unwrap();
    assert!(core_cfg.subscriptions.is_empty());
    assert_eq!(core_cfg.node_files, ["core.primary.nodes.toml"]);
    let sub_nodes = astra_model::config::nodes::validate_nodes_text(&sub_nodes_text).unwrap();
    assert_eq!(sub_nodes.outbounds.len(), 2);
    assert!(sub_nodes.subscription.as_ref().unwrap().import_groups);
    assert!(sub_nodes.proxy_groups.contains_key("AUTO-IPv4-First"));
    assert!(!out_dir.join("core.nodes.toml").exists());
    let _routing_cfg: astra_model::config::routing::RoutingConfig =
        ::toml::from_str(&routing_text).unwrap();
    fs::remove_dir_all(&dir).unwrap();
}
