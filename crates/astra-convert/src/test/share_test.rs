use astra_convert::{share::convert_links, Options};
const LINK: &str = "vless://00000000-0000-4000-8000-000000000001@example.com:52588?encryption=mlkem768x25519plus.native.0rtt.AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA&flow=xtls-rprx-vision&security=tls&sni=tls.example.com&pcs=1111111111111111111111111111111111111111111111111111111111111111&type=xhttp&path=%2Fhello%3Fa%3D1%26b%3D2&mode=auto#TW%20%E8%8A%82%E7%82%B9";
#[test]
fn vision_encryption_pin_and_xhttp_survive_import() {
    let converted = convert_links(LINK, &Options::default()).unwrap();
    let doc: toml::Value = toml::from_str(&converted.core).unwrap();
    let node = &doc["outbounds"][0];
    assert_eq!(node["tag"].as_str(), Some("TW 节点"));
    let config = &node["config"];
    assert_eq!(config["protocol"].as_str(), Some("vless"));
    assert_eq!(config["flow"].as_str(), Some("xtls-rprx-vision"));
    assert_eq!(
        config["encryption"].as_str(),
        Some("mlkem768x25519plus.native.0rtt.AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA")
    );
    assert_eq!(
        config["tls"]["server_name"].as_str(),
        Some("tls.example.com")
    );
    assert_eq!(
        config["tls"]["cert_pin_sha256"].as_str(),
        Some("1111111111111111111111111111111111111111111111111111111111111111")
    );
    assert_eq!(config["transport"]["kind"].as_str(), Some("xhttp"));
    assert_eq!(config["transport"]["path"].as_str(), Some("/hello?a=1&b=2"));
    assert_eq!(config["transport"]["mode"].as_str(), Some("auto"));
}
#[test]
fn line_lists_ipv6_reality_and_errors_are_explicit() {
    let reality = "vless://00000000-0000-4000-8000-000000000002@[::1]:443?security=reality&sni=example.com&pbk=AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA&sid=abcd&fp=chrome&type=grpc&serviceName=test#reality";
    let converted = convert_links(&format!("{LINK}\n\n{reality}"), &Options::default()).unwrap();
    assert_eq!(converted.nodes, 2);
    let doc: toml::Value = toml::from_str(&converted.core).unwrap();
    assert_eq!(
        doc["outbounds"][1]["config"]["server"].as_str(),
        Some("::1")
    );
    assert_eq!(
        doc["outbounds"][1]["config"]["tls"]["fingerprint"].as_str(),
        Some("chrome")
    );
    let dup_converted = convert_links(&format!("{LINK}\n{LINK}"), &Options::default()).unwrap();
    assert_eq!(dup_converted.nodes, 2);
    assert!(dup_converted
        .warnings
        .iter()
        .any(|w| w.contains("TW 节点-2")));
    let dup_doc: toml::Value = toml::from_str(&dup_converted.core).unwrap();
    assert_eq!(dup_doc["outbounds"][0]["tag"].as_str(), Some("TW 节点"));
    assert_eq!(dup_doc["outbounds"][1]["tag"].as_str(), Some("TW 节点-2"));
    for invalid in [
        LINK.replace("mode=auto", "secret=secret-value"),
        LINK.replace("mode=auto", "mode=auto&mode=stream-one"),
        LINK.replace("security=tls", "security=none"),
        LINK.replace("mode=auto", "allowInsecure=1"),
        LINK.replace(
            "pcs=1111111111111111111111111111111111111111111111111111111111111111",
            "pcs=bad",
        ),
    ] {
        let error = convert_links(&invalid, &Options::default()).err().unwrap();
        let error = format!("{error:#}");
        assert!(!error.contains("00000000-0000") && !error.contains("secret-value"));
    }
}

#[test]
fn quoted_multiline_reality_links_keep_distinct_unicode_labels() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    const REALITY: &str = "vless://00000000-0000-4000-8000-000000000002@edge.example.invalid:443?security=reality&encryption=none&pbk=AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA&headerType=&fp=chrome&spx=%2F&type=tcp&flow=xtls-rprx-vision&sni=front.example.invalid&sid=0123456789abcdef";
    let labels = [
        "🇦🇱 剩余流量：379.73 GB",
        "🇦🇱 距离下次重置剩余：10 天",
        "🇦🇱 套餐到期：2027-01-13",
    ];
    let lines = labels.map(|label| {
        format!(
            "{REALITY}#{}",
            percent_encoding::utf8_percent_encode(label, percent_encoding::NON_ALPHANUMERIC)
        )
    });
    let plain = lines.join("\n");
    let inputs = [
        plain.clone(),
        format!("\"{plain}\""),
        format!("'{plain}'"),
        format!("“{plain}”"),
        format!("\u{feff} \r\n\"\r\n{}\r\n\"\r\n", lines.join("\r\n\r\n")),
        lines
            .iter()
            .map(|line| format!("\"{line}\""))
            .collect::<Vec<_>>()
            .join("\r\n"),
        STANDARD.encode(format!("\u{feff}\"{plain}\"")),
        format!("\"{}\"", STANDARD.encode(&plain)),
    ];
    for input in inputs {
        assert!(astra_convert::share::is_share(&input));
        let converted = convert_links(&input, &Options::default()).unwrap();
        assert_eq!(converted.nodes, 3);
        assert_eq!(converted.warnings.len(), 1);
        assert!(converted.warnings[0].contains("spx=/"));
        let doc: toml::Value = toml::from_str(&converted.core).unwrap();
        for (node, label) in doc["outbounds"].as_array().unwrap().iter().zip(labels) {
            assert_eq!(node["tag"].as_str(), Some(label));
            assert_eq!(node["config"]["flow"].as_str(), Some("xtls-rprx-vision"));
            assert_eq!(
                node["config"]["tls"]["reality_short_id"].as_str(),
                Some("0123456789abcdef")
            );
        }
    }
}

#[test]
fn default_share_options_are_compatible_but_unsupported_behavior_is_rejected() {
    const REALITY: &str = "vless://00000000-0000-4000-8000-000000000002@edge.example.invalid:443?security=reality&encryption=none&pbk=AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA&headerType=none&spx=&type=tcp#reality";
    let converted = convert_links(REALITY, &Options::default()).unwrap();
    assert_eq!(converted.nodes, 1);
    assert!(converted.warnings.is_empty());
    for invalid in [
        REALITY.replace("headerType=none", "headerType=http"),
        REALITY.replace("spx=", "spx=%2Fprivate-spider-path"),
        REALITY.replace("security=reality", "security=tls"),
        REALITY.replace("spx=", "spx=&spx=%2F"),
    ] {
        // Single invalid link still fails with line context and no secrets.
        let single_err = convert_links(&invalid, &Options::default()).err().unwrap();
        let single_msg = format!("{single_err:#}");
        assert!(single_msg.contains("share link line 1"), "{single_msg}");
        assert!(
            !single_msg.contains("00000000-0000") && !single_msg.contains("private-spider-path"),
            "{single_msg}"
        );

        // Multi-link batch skips invalid line 2 with warning and succeeds for valid line 1.
        let batch = convert_links(&format!("\"{LINK}\n{invalid}\""), &Options::default()).unwrap();
        assert_eq!(batch.nodes, 1);
        assert!(
            batch
                .warnings
                .iter()
                .any(|w| w.contains("第 2 行分享链接已跳过：")),
            "{:?}",
            batch.warnings
        );
        let joined_warnings = batch.warnings.join("\n");
        assert!(
            !joined_warnings.contains("00000000-0000")
                && !joined_warnings.contains("private-spider-path"),
            "{joined_warnings}"
        );

        // If all links in a batch fail, return Err.
        assert!(convert_links(&format!("{invalid}\n{invalid}"), &Options::default()).is_err());
    }
    let quoted_label = LINK.replace("#TW%20%E8%8A%82%E7%82%B9", "#%22%E8%8A%82%E7%82%B9%22");
    let converted = convert_links(&format!("\"{quoted_label}\""), &Options::default()).unwrap();
    let doc: toml::Value = toml::from_str(&converted.core).unwrap();
    assert_eq!(doc["outbounds"][0]["tag"].as_str(), Some("\"节点\""));
}

#[test]
fn cli_link_and_stdin_only_write_proxy_config() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("astra-share-{}-{nonce}", std::process::id()));
    for (index, input) in [LINK, "-"].iter().enumerate() {
        let output = directory.join(index.to_string());
        let mut child = Command::new(env!("CARGO_BIN_EXE_astra-convert"))
            .args([input, "-o", output.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if *input == "-" {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(LINK.as_bytes())
                .unwrap();
        }
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(output.join("core.nodes.toml").is_file());
        assert!(!output.join("core.toml").exists());
        assert!(!output.join("core.routing.toml").exists());
        assert!(!output.join("rule.toml").exists());
        let nodes_text = std::fs::read_to_string(output.join("core.nodes.toml")).unwrap();
        let nodes_cfg = astra_model::config::nodes::validate_nodes_text(&nodes_text).unwrap();
        assert_eq!(nodes_cfg.outbounds.len(), 1);
        assert!(!nodes_text.contains("socks5_listen"));
        assert!(!String::from_utf8_lossy(&result.stderr).contains("00000000-0000"));
        std::fs::remove_file(output.join("core.nodes.toml")).unwrap();
        std::fs::remove_dir(output).unwrap();
    }
    std::fs::remove_dir(directory).unwrap();
}

#[test]
fn other_protocols_and_base64_subscription_lists() {
    use base64::{
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
        Engine,
    };
    let vmess = serde_json::json!({"v":"2","ps":"vmess-ws","add":"example.com","port":"443","id":"00000000-0000-4000-8000-000000000002","aid":0,"scy":"auto","net":"ws","type":"none","host":"cdn.example.com","path":"/ws","tls":"tls","sni":"example.com"});
    let lines = [
        format!("vmess://{}", STANDARD.encode(vmess.to_string())),
        "trojan://pass%3Aword@example.com:443?security=tls&sni=example.com&type=ws&path=%2Fws#trojan-ws".into(),
        format!("ss://{}@example.com:8388#ss-aead",URL_SAFE_NO_PAD.encode("aes-128-gcm:pass:word")),
        "tuic://00000000-0000-4000-8000-000000000003:pass%3Aword@example.com:443?sni=example.com&congestion_control=bbr&udp_relay_mode=native#tuic".into(),
        "hy2://user:pass%3Aword@example.com/?sni=example.com&obfs=salamander&obfs-password=obfs-secret#hy2".into(),
        "socks5://user:pass%3Aword@[::1]:1080#socks".into(),
    ];
    let input = lines.join("\n");
    let converted = convert_links(&input, &Options::default()).unwrap();
    assert_eq!(converted.nodes, 6);
    let doc: toml::Value = toml::from_str(&converted.core).unwrap();
    assert_eq!(
        doc["outbounds"][0]["config"]["transport"]["path"].as_str(),
        Some("/ws")
    );
    assert_eq!(
        doc["outbounds"][1]["config"]["password"].as_str(),
        Some("pass:word")
    );
    assert_eq!(
        doc["outbounds"][2]["config"]["password"].as_str(),
        Some("pass:word")
    );
    assert_eq!(
        doc["outbounds"][3]["config"]["congestion_control"].as_str(),
        Some("bbr")
    );
    assert_eq!(
        doc["outbounds"][4]["config"]["port"].as_integer(),
        Some(443)
    );
    assert_eq!(
        doc["outbounds"][4]["config"]["password"].as_str(),
        Some("user:pass:word")
    );
    assert_eq!(doc["outbounds"][5]["password"].as_str(), Some("pass:word"));
    for encoded in [STANDARD.encode(&input), URL_SAFE_NO_PAD.encode(&input)] {
        assert!(astra_convert::share::is_share(&encoded));
        assert_eq!(
            convert_links(&encoded, &Options::default()).unwrap().core,
            converted.core
        );
        assert_eq!(
            astra_convert::subscription::convert_nodes(
                &encoded,
                &Options::default(),
                "test",
                false
            )
            .unwrap()
            .nodes,
            6
        );
    }
    let legacy = format!(
        "ss://{}#old",
        STANDARD.encode("aes-128-gcm:pass@example.com:8388")
    );
    assert_eq!(
        convert_links(&legacy, &Options::default()).unwrap().nodes,
        1
    );
}
#[test]
fn unsupported_options_never_echo_secrets_even_when_skipped_in_batch() {
    for link in [
        "ss://YWVzLTEyOC1nY206c2VjcmV0@example.com:8388?plugin=secret-plugin#ss",
        "hy2://secret@example.com?insecure=1#hy",
        "hy2://secret@example.com?obfs=gecko&obfs-password=secret#hy",
        "tuic://00000000-0000-4000-8000-000000000003:secret@example.com:443?alpn=h3#tuic",
        "trojan://secret@example.com:443?type=kcp#trojan",
    ] {
        let error = convert_links(link, &Options::default()).err().unwrap();
        assert!(!format!("{error:#}").contains("secret"));

        let batch = convert_links(&format!("{LINK}\n{link}"), &Options::default()).unwrap();
        assert_eq!(batch.nodes, 1);
        let joined = batch.warnings.join("\n");
        assert!(joined.contains("第 2 行分享链接已跳过："), "{joined}");
        assert!(!joined.contains("secret"), "{joined}");

        let all_bad = convert_links(&format!("{link}\n{link}"), &Options::default())
            .err()
            .unwrap();
        assert!(!format!("{all_bad:#}").contains("secret"));
    }
}

#[test]
fn bare_cr_comments_same_line_links_mixed_batch_and_tag_dedup() {
    use astra_convert::share::{convert_links_nodes, is_share};
    use base64::{engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD}, Engine};

    let ss_a = format!(
        "ss://{}@example.com:8388#My%20HK%20Node",
        URL_SAFE_NO_PAD.encode("aes-256-gcm:secret-pass-a")
    );
    let ss_b = format!(
        "ss://{}@example.net:8389#My%20JP%20Node",
        URL_SAFE_NO_PAD.encode("aes-256-gcm:secret-pass-b")
    );
    let vmess_aid1 = format!(
        "vmess://{}",
        STANDARD.encode(
            serde_json::json!({
                "v": "2",
                "ps": "Legacy Aid1",
                "add": "vmess.example.com",
                "port": "443",
                "id": "00000000-0000-4000-8000-000000000002",
                "aid": "1",
                "scy": "auto",
                "net": "tcp",
                "type": "none"
            })
            .to_string()
        )
    );

    // 1. Bare \r separators, comments, and blank lines.
    let cr_input = format!("# header comment\r\r{ss_a}\r{vmess_aid1}\r{ss_b}\r");
    assert!(is_share(&cr_input));
    let cr_nodes = convert_links_nodes(&cr_input, &Options::default()).unwrap();
    assert_eq!(cr_nodes.nodes, 2);
    assert!(
        cr_nodes
            .warnings
            .iter()
            .any(|w| w.contains("第 4 行分享链接已跳过：") && w.contains("alterId")),
        "{:?}",
        cr_nodes.warnings
    );
    let warnings_joined = cr_nodes.warnings.join("\n");
    assert!(!warnings_joined.contains("secret-pass"), "{warnings_joined}");
    let parsed_nodes =
        astra_model::config::nodes::validate_nodes_text(&cr_nodes.nodes_toml).unwrap();
    assert_eq!(parsed_nodes.outbounds[0].tag(), "My HK Node");
    assert_eq!(parsed_nodes.outbounds[1].tag(), "My JP Node");

    // 2. Base64-encoded bare-\r list.
    let cr_b64 = STANDARD.encode(&cr_input);
    assert!(is_share(&cr_b64));
    assert_eq!(
        convert_links_nodes(&cr_b64, &Options::default())
            .unwrap()
            .nodes,
        2
    );

    // 3. Same-line whitespace-separated links while preserving spaces inside #fragment.
    let ss_space_frag = format!(
        "ss://{}@example.org:8390#Tag With Spaces",
        URL_SAFE_NO_PAD.encode("aes-256-gcm:secret-pass-c")
    );
    let same_line = format!("{ss_space_frag}   \"{ss_b}\"  {vmess_aid1}");
    assert!(is_share(&same_line));
    let same_res = convert_links_nodes(&same_line, &Options::default()).unwrap();
    assert_eq!(same_res.nodes, 2);
    let same_parsed =
        astra_model::config::nodes::validate_nodes_text(&same_res.nodes_toml).unwrap();
    assert_eq!(same_parsed.outbounds[0].tag(), "Tag With Spaces");
    assert_eq!(same_parsed.outbounds[1].tag(), "My JP Node");

    // 4. Duplicate, reserved, and >64-byte UTF-8 tag deduplication.
    let long_utf8 = "测".repeat(25); // 75 bytes
    let long_encoded =
        percent_encoding::utf8_percent_encode(&long_utf8, percent_encoding::NON_ALPHANUMERIC);
    let reserved_and_dup = [
        format!("ss://{}@1.1.1.1:8388#PROXY", URL_SAFE_NO_PAD.encode("aes-256-gcm:p1")),
        format!("ss://{}@1.1.1.2:8388#DIRECT", URL_SAFE_NO_PAD.encode("aes-256-gcm:p2")),
        format!("ss://{}@1.1.1.3:8388#REJECT", URL_SAFE_NO_PAD.encode("aes-256-gcm:p3")),
        format!("ss://{}@1.1.1.4:8388#{long_encoded}", URL_SAFE_NO_PAD.encode("aes-256-gcm:p4")),
        format!("ss://{}@1.1.1.5:8388#{long_encoded}", URL_SAFE_NO_PAD.encode("aes-256-gcm:p5")),
    ]
    .join("\r\n");
    let dedup_res = convert_links_nodes(&reserved_and_dup, &Options::default()).unwrap();
    assert_eq!(dedup_res.nodes, 5);
    let dedup_cfg =
        astra_model::config::nodes::validate_nodes_text(&dedup_res.nodes_toml).unwrap();
    let tags: Vec<&str> = dedup_cfg.outbounds.iter().map(|o| o.tag()).collect();
    assert_eq!(tags[0], "PROXY-2");
    assert_eq!(tags[1], "DIRECT-2");
    assert_eq!(tags[2], "REJECT-2");
    assert!(tags[3].len() <= 64);
    assert!(tags[4].len() <= 64);
    assert!(tags[4].ends_with("-2"));
    assert_ne!(tags[3], tags[4]);

    // 5. CLI accepts .txt and extensionless files containing mixed share links without checking extension.
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("astra-share-txt-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let txt_path = dir.join("proxy_links.txt");
    let out_dir = dir.join("out");
    std::fs::write(&txt_path, &cr_input).unwrap();
    let cli = std::process::Command::new(env!("CARGO_BIN_EXE_astra-convert"))
        .arg(&txt_path)
        .args(["-o", out_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let written = std::fs::read_to_string(out_dir.join("core.nodes.toml")).unwrap();
    assert_eq!(
        astra_model::config::nodes::validate_nodes_text(&written)
            .unwrap()
            .outbounds
            .len(),
        2
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
