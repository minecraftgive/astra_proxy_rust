use super::*;
fn config(extra: &str, nodes: usize) -> ProxyConfig {
    let mut text = format!("socks5_listen='127.0.0.1:1080'\n{extra}\n");
    for index in 0..nodes {
        text.push_str(&format!(
            "[[outbounds]]\nkind='socks5'\ntag='node{index}'\nserver='127.0.0.1:1081'\n"
        ));
    }
    toml::from_str(&text).unwrap()
}
#[test]
fn standalone_selection_is_explicit_and_never_direct() {
    let single = config("standalone=true", 1);
    single.validate().unwrap();
    assert_eq!(single.standalone_tag().unwrap().as_deref(), Some("node0"));
    let multiple = config("standalone=true\nstandalone_outbound='node1'", 2);
    multiple.validate().unwrap();
    assert_eq!(multiple.standalone_tag().unwrap().as_deref(), Some("node1"));
    assert!(toml::from_str::<ProxyConfig>(
        "socks5_listen='127.0.0.1:1080'\n[routing]\ndefault_action='direct'\n"
    )
    .is_err());
    for invalid in [
        config("standalone=true", 0),
        config("standalone=true", 2),
        config("standalone=true\nstandalone_outbound='missing'", 1),
        config("standalone_outbound='node0'", 1),
        config("", 1),
    ] {
        assert!(invalid.validate().is_err());
    }
    let normal = config("", 0);
    let routing: astra_model::config::routing::RoutingConfig =
        toml::from_str("default_action='direct'\n").unwrap();
    normal.validate_with_routing(Some(&routing)).unwrap();
    assert_eq!(normal.standalone_tag().unwrap(), None);
}
