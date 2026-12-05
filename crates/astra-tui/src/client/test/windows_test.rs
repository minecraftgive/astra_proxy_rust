use super::*;
#[test]
fn arguments_keep_custom_storage_language_instance_and_literal_paths() {
    let context = Context {
        executable: "C:/Astra space/astra-tui.exe".into(),
        home: "C:/state space".into(),
        config: "C:/配置&config".into(),
        bin: "C:/core;bin".into(),
        language: Language::Traditional,
    };
    let launch = Launch {
        view: Some(View::Connections),
        instance: Some("edge".into()),
    };
    let args = context.arguments(&launch);
    assert!(args.windows(2).any(|a| a
        == [
            OsString::from("--state-dir"),
            context.home.clone().into_os_string()
        ]));
    for pair in [
        ["--lang", "zh-TW"],
        ["--view", "connections"],
        ["--instance", "edge"],
    ] {
        assert!(args.windows(2).any(|a| a == pair.map(OsString::from)));
    }
    assert!(View::parse("bad").is_err());
    assert_eq!(View::parse("tools").unwrap(), View::Rules);
    assert_eq!(View::parse("dashboard").unwrap(), View::Dashboard);
    assert_eq!(View::Dns.page(), Some(crate::client::navigation::ACTIVITY));
    assert_eq!(
        View::Settings.page(),
        Some(crate::client::navigation::SETTINGS)
    );
    for view in [
        View::Dashboard,
        View::Proxies,
        View::Activity,
        View::Connections,
        View::Dns,
        View::Nodes,
        View::Rules,
        View::Doctor,
        View::Logs,
        View::Profiles,
        View::Settings,
        View::TuiLog,
        View::Diagnostics,
    ] {
        let name = view.name();
        let expected = match view {
            View::Nodes => View::Proxies,
            View::Diagnostics => View::Doctor,
            other => other,
        };
        assert_eq!(View::parse(name).unwrap(), expected);
    }
}
