use super::*;

#[test]
fn diagnostic_connect_timeout_defaults_and_rejects_invalid_values() {
    use astra_model::config::proxy::ProxyConfig;
    let source = "socks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='socks5'\ntag='node'\nserver='127.0.0.1:1081'\n";
    let document = Document::parse(source).unwrap();
    document.validate_structure().unwrap();
    let parse = |text: &str| toml::from_str::<ProxyConfig>(text).unwrap();
    assert_eq!(parse(source).diagnostic_connect_timeout_secs, 3);
    assert_eq!(parse(source).connect_timeout_secs, 8);
    for invalid in ["0", "61", "-1", "'15'", "1.5", "18446744073709551615"] {
        assert!(Document::parse(
            &format!("diagnostic_connect_timeout_secs={invalid}\n{source}")
        )
        .and_then(|document| document.validate_structure())
        .is_err());
    }
}

fn roundtrip_auto_start(text: &str) -> (bool, String) {
    let config: astra_model::config::proxy::ProxyConfig = toml::from_str(text).unwrap();
    let serialized = toml::to_string(&config).unwrap();
    let restored: astra_model::config::proxy::ProxyConfig = toml::from_str(&serialized).unwrap();
    assert_eq!(config.auto_start, restored.auto_start);
    (restored.auto_start, serialized)
}

#[test]
fn instance_auto_start_is_opt_in_and_roundtrips() {
    let template = Document::template();
    assert_eq!(
        toml::from_str::<toml::Value>(&template).unwrap()["auto_start"].as_bool(),
        Some(false)
    );
    let legacy = template.replace("auto_start = false\n", "");
    assert!(!roundtrip_auto_start(&legacy).0);
    for enabled in [false, true] {
        let text = format!("auto_start = {enabled}\n{legacy}");
        Document::parse(&text)
            .unwrap()
            .validate_structure()
            .unwrap();
        let (restored, serialized) = roundtrip_auto_start(&text);
        assert_eq!(restored, enabled);
        assert_eq!(
            toml::from_str::<toml::Value>(&serialized).unwrap()["auto_start"].as_bool(),
            Some(enabled)
        );
    }
    for invalid in ["'true'", "1", "[]"] {
        assert!(
            Document::parse(&format!("auto_start = {invalid}\n{legacy}"))
                .unwrap()
                .validate_structure()
                .is_err()
        );
    }
}

#[test]
fn all_templates_and_routing_templates_parse_and_validate() {
    Document::parse(&Document::template())
        .unwrap()
        .validate_structure()
        .unwrap();
    assert!(Document::validate_routing_structure(&Document::routing_template()).is_ok());
    assert!(
        Document::routing_template_for("socks5_listen='127.0.0.1:1080'\n").contains("\"direct\"")
    );
    let source = "socks5_listen='127.0.0.1:1080'\n[[outbounds]]\ntag='first'\nkind='socks5'\nserver='127.0.0.1:1081'\n";
    assert!(Document::routing_template_for(source).contains("\"proxy:PROXY\""));
    assert!(Document::parse("[[").is_err());
    assert!(Document::parse(&" ".repeat(DOCUMENT_LIMIT + 1)).is_err());
}

#[test]
fn structure_validation_runs_without_resource_or_host_access() {
    let inline_routing = Document::parse(
        "socks5_listen='127.0.0.1:1080'\n[routing]\ndefault_action='direct'\n",
    )
    .unwrap();
    assert!(inline_routing.validate_structure().is_err());
    assert!(Document::validate_routing_structure(
        "default_action='direct'\n[[rules]]\nkind='port'\nvalue='0'\naction='direct'\n",
    )
    .is_err());
}

#[test]
fn local_drive_binding_aliases_cannot_choose_conflicting_exits() {
    let binding = r"[process_bindings.'\\?\C:\Apps\Test.exe']
kind='direct'
";
    let document = Document::parse(binding).unwrap();
    document.validate_structure().unwrap();
    let conflict = format!("{binding}\n[process_bindings.'c:\\apps\\TEST.exe']\nkind='block'\n");
    let document = Document::parse(&conflict).unwrap();
    assert!(document.validate_structure().is_err());
}
