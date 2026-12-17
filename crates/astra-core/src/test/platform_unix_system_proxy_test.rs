use super::*;
#[test]
fn system_settings_plan_restores_original_endpoint_and_enable_states() {
    let config: ProxyConfig = toml::from_str("mixed_listen='127.0.0.1:7891'\nsocks5_listen='127.0.0.1:1080'\n[system_proxy]\nservices=['Wi-Fi']\n[[outbounds]]\nkind='socks5'\ntag='node'\nserver='127.0.0.1:7890'\n").unwrap();
    if !cfg!(target_os = "macos") {
        return;
    }
    let plan = plan(&config, |args| {
        if args[1].ends_with("proxy") {
            Ok(
                "Enabled: No\nServer: original.example\nPort: 1234\nAuthenticated Proxy Enabled: 0"
                    .into(),
            )
        } else {
            Ok("Enabled: Yes".into())
        }
    })
    .unwrap();
    assert_eq!(plan.len(), 8);
    for pair in plan[2..].as_chunks::<2>().0 {
        assert_eq!(pair[0].apply.last().unwrap(), "7891");
        assert_eq!(&pair[1].restore[3..], &["original.example", "1234"]);
        assert_eq!(pair[0].restore.last().unwrap(), "off");
    }
    assert!(plan[..2]
        .iter()
        .all(|change| change.restore.last().unwrap() == "on"));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_plan_preserves_matching_enabled_endpoint() {
    let config: ProxyConfig = toml::from_str(
        "mixed_listen='127.0.0.1:7891'\n[system_proxy]\nservices=['Wi-Fi']\n[[outbounds]]\nkind='socks5'\ntag='node'\nserver='127.0.0.1:7890'\n",
    )
    .unwrap();
    let plan = plan(&config, |args| {
        if args[1].ends_with("proxy") {
            Ok(
                "Enabled: Yes\nServer: 127.0.0.1\nPort: 7891\nAuthenticated Proxy Enabled: 0"
                    .into(),
            )
        } else {
            Ok("Enabled: Yes".into())
        }
    })
    .unwrap();
    for pair in plan[2..].as_chunks::<2>().0 {
        assert_eq!(pair[0].restore.last().unwrap(), "on");
        assert_eq!(&pair[1].restore[3..], &["127.0.0.1", "7891"]);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_plan_skips_redundant_disabled_protocol_and_matching_disabled_endpoint() {
    let config: ProxyConfig = toml::from_str(
        "http_listen='127.0.0.1:7891'\n[system_proxy]\nservices=['Wi-Fi']\n[[outbounds]]\nkind='socks5'\ntag='node'\nserver='127.0.0.1:7890'\n",
    )
    .unwrap();
    let changes = plan(&config, |args| {
        Ok(match args[1].as_str() {
            "-getautoproxyurl" => "URL: (null)\nEnabled: No".into(),
            "-getproxyautodiscovery" => "Auto Proxy Discovery: Off".into(),
            "-getsocksfirewallproxy" => {
                "Enabled: No\nServer: \nPort: 0\nAuthenticated Proxy Enabled: 0".into()
            }
            _ => "Enabled: No\nServer: 127.0.0.1\nPort: 7891\nAuthenticated Proxy Enabled: 0".into(),
        })
    })
    .unwrap();
    // SOCKS is disabled and unconfigured -> skipped.
    // HTTP & HTTPS already have 127.0.0.1:7891 while disabled -> 1 state toggle each.
    assert_eq!(changes.len(), 2);
    assert_eq!(
        changes[0].apply,
        args(&["/usr/sbin/networksetup", "-setwebproxystate", "Wi-Fi", "on"])
    );
    assert_eq!(
        changes[0].restore,
        args(&["/usr/sbin/networksetup", "-setwebproxystate", "Wi-Fi", "off"])
    );
    assert_eq!(
        changes[1].apply,
        args(&[
            "/usr/sbin/networksetup",
            "-setsecurewebproxystate",
            "Wi-Fi",
            "on"
        ])
    );
    assert_eq!(
        changes[1].restore,
        args(&[
            "/usr/sbin/networksetup",
            "-setsecurewebproxystate",
            "Wi-Fi",
            "off"
        ])
    );
}
#[cfg(target_os = "linux")]
#[test]
fn gnome_snapshot_captures_restored_values_and_expected_overrides() {
    let config: ProxyConfig=toml::from_str("mixed_listen='127.0.0.1:7891'\n[system_proxy]\n[[outbounds]]\nkind='socks5'\ntag='node'\nserver='127.0.0.1:7890'\n").unwrap();
    let restored = |args: &[String]| -> Result<String> {
        Ok(match args[3].as_str() {
            "host" => "'original.proxy'",
            "port" => "3128",
            "mode" => "'auto'",
            "use-same-proxy" => "true",
            _ => panic!("unexpected key"),
        }
        .into())
    };
    let changes = plan(&config, restored).unwrap();
    let snapshot = checks_with(&changes, restored).unwrap();
    assert_eq!(snapshot.len(), 9);
    let mode = snapshot.iter().find(|c| c.query[3] == "mode").unwrap();
    assert_eq!(mode.before, "'auto'");
    assert_eq!(mode.expected, "'manual'");
    let http = snapshot
        .iter()
        .find(|c| c.query[2] == "org.gnome.system.proxy.http" && c.query[3] == "host")
        .unwrap();
    assert_eq!(http.before, "'original.proxy'");
    assert_eq!(http.expected, "'127.0.0.1'");
    for change in changes {
        assert!(!change.restore.iter().any(|s| s.contains("7891")));
    }
    assert!(compatible(
        "Enabled: Yes\nServer: original\nPort: 3128",
        "Enabled: No\nServer: original\nPort: 3128",
        "Enabled: Yes\nServer: localhost\nPort: 7891"
    ));
    assert!(!compatible(
        "Enabled: Yes\nServer: external\nPort: 3128",
        "Enabled: No\nServer: original\nPort: 3128",
        "Enabled: Yes\nServer: localhost\nPort: 7891"
    ));
}
#[test]
fn recovery_rejects_arbitrary_commands_before_execution() {
    let path =
        std::env::temp_dir().join(format!("astra-recovery-test-{}.toml", std::process::id()));
    std::fs::write(&path, "[[changes]]\napply=[]\nrestore=['/bin/false']\n").unwrap();
    assert!(recover(&path)
        .unwrap_err()
        .to_string()
        .contains("unsupported command"));
    assert!(path.exists());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn external_proxy_change_does_not_block_other_properties() {
    let query = |scheme: &str| args(&["gsettings", "get", scheme, "host"]);
    let mut live = std::collections::HashMap::new();
    let mut checks = vec![];
    let mut changes = vec![];
    for (scheme, value) in [
        ("org.gnome.system.proxy.http", "'changed'"),
        ("org.gnome.system.proxy.socks", "'astra'"),
    ] {
        live.insert(scheme.to_owned(), value.to_owned());
        checks.push(Check {
            query: query(scheme),
            before: "'original'".into(),
            expected: "'astra'".into(),
            service_id: None,
        });
        changes.push(Change {
            apply: args(&["gsettings", "set", scheme, "host", "'astra'"]),
            restore: args(&["gsettings", "set", scheme, "host", "'original'"]),
        });
    }
    let error = restore_properties(&changes, &checks, |cmd| {
        let value = live.get_mut(&cmd[2]).unwrap();
        if cmd[1] == "set" {
            *value = cmd[4].clone()
        }
        Ok(value.clone())
    })
    .unwrap_err();
    assert!(error.to_string().contains("changed externally"));
    assert_eq!(live["org.gnome.system.proxy.http"], "'changed'");
    assert_eq!(live["org.gnome.system.proxy.socks"], "'original'");
}

#[test]
fn automatic_recovery_preserves_legacy_proxy_without_service_identity() {
    let snapshot: Snapshot = toml::from_str(
        "changes=[]\n[[checks]]\nquery=['/usr/sbin/networksetup','-getwebproxy','Wi-Fi']\nbefore='old'\nexpected='new'",
    ).unwrap();
    let error = recover_snapshot(Path::new("unused"), &snapshot).unwrap_err();
    assert!(error.to_string().contains("lacks macOS service identity"));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "writes only to the explicitly named disposable macOS network service"]
fn macos_disposable_service_preserves_matching_proxy() -> Result<()> {
    let service =
        std::env::var("ASTRA_TEST_MACOS_SERVICE").context("set the disposable service name")?;
    ensure!(!service.is_empty(), "missing service name");
    let mut config: ProxyConfig = toml::from_str("mixed_listen='127.0.0.1:37891'\n[system_proxy]\n[[outbounds]]\nkind='socks5'\ntag='node'\nserver='127.0.0.1:9'")?;
    config.system_proxy.as_mut().unwrap().services = vec![service.clone()];
    let baseline = checks_with(&plan(&config, command)?, command)?;
    let http = command(&args(&["/usr/sbin/networksetup", "-getwebproxy", &service]))?;
    ensure!(
        http.lines().any(|line| line == "Enabled: Yes")
            && http.lines().any(|line| line == "Server: 127.0.0.1")
            && http.lines().any(|line| line == "Port: 37891"),
        "fixture requires an enabled HTTP proxy at 127.0.0.1:37891"
    );
    let journal =
        std::env::temp_dir().join(format!("astra-test-proxy-{}.toml", uuid::Uuid::new_v4()));
    let mut guard = Guard::apply(&config, &journal)?;
    guard.restore()?;
    for check in baseline {
        assert_eq!(command(&check.query)?, check.before);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn macos_helper_proxy_apply_and_unavailable_fallback() {
    use astra_platform::macos_helper::{
        self, HelperDnsOp, HelperHandlers, HelperProxyOp, HelperRoute, OpenedUtun, UtunSpec,
    };
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };

    struct RecordingHandlers {
        batches: Arc<Mutex<Vec<Vec<HelperProxyOp>>>>,
    }
    impl HelperHandlers for RecordingHandlers {
        fn open_utun(&self, _: UtunSpec) -> std::io::Result<OpenedUtun> {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "unused",
            ))
        }
        fn apply_routes(&self, _: &[HelperRoute], _: &[HelperRoute]) -> std::io::Result<()> {
            Ok(())
        }
        fn apply_system_proxy(&self, ops: &[HelperProxyOp]) -> std::io::Result<()> {
            self.batches.lock().unwrap().push(ops.to_vec());
            Ok(())
        }
        fn apply_system_dns(&self, _: &[HelperDnsOp]) -> std::io::Result<()> {
            Ok(())
        }
    }

    let changes = vec![Change {
        apply: args(&[
            "/usr/sbin/networksetup",
            "-setwebproxy",
            "Wi-Fi",
            "127.0.0.1",
            "7890",
        ]),
        restore: args(&["/usr/sbin/networksetup", "-setwebproxystate", "Wi-Fi", "off"]),
    }];

    // 1. Unavailable socket -> returns None so caller falls back to networksetup.
    let dir = tempfile::TempDir::new().unwrap();
    let missing = dir.path().join("missing-helper.sock");
    std::env::set_var(macos_helper::SOCKET_ENV_VAR, &missing);
    macos_helper::invalidate_availability_cache();
    assert!(try_apply_via_macos_helper(&changes).is_none());

    // 2. Running mock helper -> applies via RPC and restores on explicit call.
    let sock = dir.path().join("helper.sock");
    let batches = Arc::new(Mutex::new(Vec::new()));
    let listener = macos_helper::bind_daemon(&sock).unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_flag = Arc::clone(&shutdown);
    let handlers = Arc::new(RecordingHandlers {
        batches: Arc::clone(&batches),
    });
    let server = std::thread::spawn(move || {
        let _ = macos_helper::serve_daemon(listener, handlers, Some(shutdown_flag));
    });

    std::env::set_var(macos_helper::SOCKET_ENV_VAR, &sock);
    macos_helper::invalidate_availability_cache();
    let mut session = try_apply_via_macos_helper(&changes).expect("helper session should succeed");
    session.restore_system_proxy(None).unwrap();
    drop(session);

    shutdown.store(true, Ordering::Relaxed);
    let _ = server.join();
    std::env::remove_var(macos_helper::SOCKET_ENV_VAR);
    macos_helper::invalidate_availability_cache();

    let recorded = batches.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!(
        recorded[0],
        vec![HelperProxyOp::SetWebProxy {
            service: "Wi-Fi".into(),
            host: "127.0.0.1".into(),
            port: 7890,
        }]
    );
    assert_eq!(
        recorded[1],
        vec![HelperProxyOp::SetWebProxyState {
            service: "Wi-Fi".into(),
            enabled: false,
        }]
    );
}
