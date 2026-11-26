use super::*;

#[test]
fn diagnostic_connect_timeout_defaults_and_rejects_invalid_values() {
    use astra_model::config::proxy::ProxyConfig;
    let source = "standalone=true\nsocks5_listen='127.0.0.1:1080'\n[[outbounds]]\nkind='socks5'\ntag='node'\nserver='127.0.0.1:1081'\n";
    let document = Document::parse(CoreKind::Core, source).unwrap();
    document.validate_structure().unwrap();
    let parse = |text: &str| toml::from_str::<ProxyConfig>(text).unwrap();
    assert_eq!(parse(source).diagnostic_connect_timeout_secs, 3);
    assert_eq!(parse(source).connect_timeout_secs, 8);
    for invalid in ["0", "61", "-1", "'15'", "1.5", "18446744073709551615"] {
        assert!(Document::parse(
            CoreKind::Core,
            &format!("diagnostic_connect_timeout_secs={invalid}\n{source}")
        )
        .and_then(|document| document.validate_structure())
        .is_err());
    }
}

fn roundtrip_auto_start(kind: CoreKind, text: &str) -> (bool, String) {
    macro_rules! roundtrip {
        ($config:ty) => {{
            let config: $config = toml::from_str(text).unwrap();
            let serialized = toml::to_string(&config).unwrap();
            let restored: $config = toml::from_str(&serialized).unwrap();
            assert_eq!(config.auto_start, restored.auto_start);
            (restored.auto_start, serialized)
        }};
    }
    match kind {
        CoreKind::Core => roundtrip!(astra_model::config::proxy::ProxyConfig),
        CoreKind::Server => roundtrip!(astra_model::config::server::Config),
    }
}

#[test]
fn instance_auto_start_is_opt_in_and_roundtrips_for_every_core_kind() {
    for kind in [CoreKind::Core, CoreKind::Server] {
        let template = Document::template(kind);
        assert_eq!(
            toml::from_str::<toml::Value>(&template).unwrap()["auto_start"].as_bool(),
            Some(false)
        );
        let legacy = template.replace("auto_start = false\n", "");
        assert!(!roundtrip_auto_start(kind, &legacy).0);
        for enabled in [false, true] {
            let text = format!("auto_start = {enabled}\n{legacy}");
            Document::parse(kind, &text)
                .unwrap()
                .validate_structure()
                .unwrap();
            let (restored, serialized) = roundtrip_auto_start(kind, &text);
            assert_eq!(restored, enabled);
            assert_eq!(
                toml::from_str::<toml::Value>(&serialized).unwrap()["auto_start"].as_bool(),
                Some(enabled)
            );
        }
        for invalid in ["'true'", "1", "[]"] {
            assert!(
                Document::parse(kind, &format!("auto_start = {invalid}\n{legacy}"))
                    .unwrap()
                    .validate_structure()
                    .is_err()
            );
        }
    }
}

#[test]
fn all_templates_and_routing_templates_parse_and_validate() {
    for kind in [CoreKind::Core, CoreKind::Server] {
        Document::parse(kind, &Document::template(kind))
            .unwrap()
            .validate_structure()
            .unwrap();
    }
    assert!(Document::validate_routing_structure(&Document::routing_template()).is_ok());
    assert!(
        Document::routing_template_for("socks5_listen='127.0.0.1:1080'\n").contains("\"direct\"")
    );
    let source = "socks5_listen='127.0.0.1:1080'\n[[outbounds]]\ntag='first'\nkind='socks5'\nserver='127.0.0.1:1081'\n";
    assert!(Document::routing_template_for(source).contains("\"proxy:PROXY\""));
    assert!(Document::parse(CoreKind::Core, "[[").is_err());
    assert!(Document::parse(CoreKind::Core, &" ".repeat(DOCUMENT_LIMIT + 1)).is_err());
}

#[test]
fn structure_validation_runs_without_resource_or_host_access() {
    let server = Document::parse(CoreKind::Server, "[[listeners]]\ntag='tls'\nprotocol='trojan'\nlisten='127.0.0.1:443'\n[[listeners.users]]\nname='owner'\npassword='secret'\n[listeners.tls]\ncertificate='missing-cert.pem'\nprivate_key='missing-key.pem'\n").unwrap();
    server.validate_structure().unwrap();
    let inline_routing = Document::parse(
        CoreKind::Core,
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
    let document = Document::parse(CoreKind::Core, binding).unwrap();
    document.validate_structure().unwrap();
    let conflict = format!("{binding}\n[process_bindings.'c:\\apps\\TEST.exe']\nkind='block'\n");
    let document = Document::parse(CoreKind::Core, &conflict).unwrap();
    assert!(document.validate_structure().is_err());
}
