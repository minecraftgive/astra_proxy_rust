use super::*;
#[test]
fn matching_proxy_requires_all_managed_properties() {
    let original = Settings {
        flags: 3,
        server: Some("127.0.0.1:8080".into()),
        bypass: Some("<local>".into()),
        auto_config_url: None,
    };
    let mut actual = original.clone();
    actual.auto_config_url = Some(String::new());
    assert!(matches_expected(&actual, &original));
    actual.server = Some("another.proxy:3128".into());
    assert!(!matches_expected(&actual, &original));
    actual = original.clone();
    actual.flags = 1;
    assert!(!matches_expected(&actual, &original));
    actual = original.clone();
    actual.auto_config_url = Some("https://example.invalid/pac".into());
    assert!(!matches_expected(&actual, &original));
}

#[test]
fn partial_restore_keeps_external_bypass_and_does_not_rewrite_untouched_pac() {
    let original = Settings {
        flags: 5,
        server: Some("before.invalid:3128".into()),
        bypass: Some("intranet".into()),
        auto_config_url: Some("http://before.invalid/proxy.pac".into()),
    };
    let expected = Settings {
        flags: 3,
        server: Some("127.0.0.1:8080".into()),
        bypass: Some("<local>".into()),
        auto_config_url: None,
    };
    let actual = std::cell::RefCell::new(Settings {
        bypass: Some("external.invalid".into()),
        auto_config_url: original.auto_config_url.clone(),
        ..expected.clone()
    });
    let mut restored = vec![];
    let result = restore_options(
        &original,
        Some(&expected),
        || Ok(actual.borrow().clone()),
        |option| {
            let mut state = actual.borrow_mut();
            match option {
                INTERNET_PER_CONN_FLAGS => state.flags = original.flags,
                INTERNET_PER_CONN_PROXY_SERVER => state.server.clone_from(&original.server),
                _ => panic!("unexpected write to option {option}"),
            }
            restored.push(option);
            Ok(())
        },
    );
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("changed externally"));
    assert_eq!(
        restored,
        [INTERNET_PER_CONN_PROXY_SERVER, INTERNET_PER_CONN_FLAGS]
    );
    assert_eq!(actual.borrow().bypass.as_deref(), Some("external.invalid"));
}

#[test]
fn abandoned_proxy_journal_cannot_claim_another_run_at_the_same_path() {
    let path = Path::new("proxy-state.toml");
    let token = uuid::Uuid::new_v4();
    let settings = Settings {
        flags: 1,
        server: None,
        bypass: None,
        auto_config_url: None,
    };
    let mut snapshot = Snapshot {
        provider: "windows-wininet-lan".into(),
        version: 2,
        token: Some(token),
        original: settings.clone(),
        expected: Some(settings),
    };
    let marker = serde_json::to_string(&Claim {
        path: path.to_owned(),
        token,
    })
    .unwrap();
    assert!(owns_snapshot(&marker, path, &snapshot).unwrap());
    assert!(!owns_snapshot("", path, &snapshot).unwrap());
    snapshot.token = Some(uuid::Uuid::new_v4());
    assert!(owns_snapshot(&marker, path, &snapshot).is_err());
}

#[test]
fn changed_options_skips_already_matching_wininet_values() {
    let target = Settings {
        flags: PROXY_TYPE_DIRECT | PROXY_TYPE_PROXY,
        server: Some("127.0.0.1:7891".into()),
        bypass: Some("<local>".into()),
        auto_config_url: Some(String::new()),
    };
    let same = Settings {
        auto_config_url: None,
        ..target.clone()
    };
    assert!(changed_options(&same, &target).is_empty());

    let partial = Settings {
        flags: PROXY_TYPE_DIRECT,
        server: Some("127.0.0.1:7891".into()),
        bypass: Some("<local>".into()),
        auto_config_url: None,
    };
    assert_eq!(changed_options(&partial, &target), [INTERNET_PER_CONN_FLAGS]);
}
