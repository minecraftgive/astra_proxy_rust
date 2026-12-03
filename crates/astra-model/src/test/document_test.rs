use super::Platform;

#[test]
fn runtime_options_follow_the_target_platform() {
    let profile: toml::Table = toml::from_str(
        r"mixed_listen = '127.0.0.1:1080'
        [process_bindings.'C:\browser.exe']
        kind = 'block'
        [tproxy]
        listen = '127.0.0.1:7893'
        [redirect]
        listen = '127.0.0.1:7894'
        [system_proxy]
        services = ['Wi-Fi']
        [tun]",
    )
    .unwrap();
    for (platform, mut expected) in [
        (
            Platform::Windows,
            vec!["tproxy", "redirect", "system_proxy.services"],
        ),
        (
            Platform::Linux,
            vec!["process_bindings", "system_proxy.services"],
        ),
        (
            Platform::Macos,
            vec!["process_bindings", "tproxy", "redirect"],
        ),
        (
            Platform::Other,
            vec![
                "process_bindings",
                "tproxy",
                "redirect",
                "system_proxy",
                "tun",
            ],
        ),
    ] {
        let mut config = profile.clone();
        let mut ignored = platform.filter_core_options(&mut config);
        ignored.sort();
        expected.sort_unstable();
        assert_eq!(ignored, expected);
        assert!(platform.filter_core_options(&mut config).is_empty());
        assert_eq!(config["mixed_listen"], profile["mixed_listen"]);
        for key in [
            "process_bindings",
            "tproxy",
            "redirect",
            "system_proxy",
            "tun",
        ] {
            assert_eq!(config.contains_key(key), platform.option(None, key));
        }
        if platform == Platform::Macos {
            assert_eq!(config["system_proxy"], profile["system_proxy"]);
        } else if let Some(proxy) = config.get("system_proxy") {
            assert!(proxy.get("services").is_none());
        }
    }
}

#[test]
fn empty_platform_options_do_not_warn() {
    let mut config = toml::from_str("process_bindings = {}\nsystem_proxy.services = []").unwrap();
    assert!(Platform::Linux.filter_core_options(&mut config).is_empty());
}

#[test]
fn core_kind_serializes_core_and_server_only() {
    assert_eq!(
        serde_json::to_string(&crate::CoreKind::Core).unwrap(),
        "\"core\""
    );
    assert_eq!(
        serde_json::to_string(&crate::CoreKind::Server).unwrap(),
        "\"server\""
    );
    assert!(serde_json::from_str::<crate::CoreKind>("\"proxy\"").is_err());
    assert!(serde_json::from_str::<crate::CoreKind>("\"rule\"").is_err());
    assert_eq!(
        crate::CoreKind::Core.binary(),
        if cfg!(windows) {
            "astra-core.exe"
        } else {
            "astra-core"
        }
    );
}
