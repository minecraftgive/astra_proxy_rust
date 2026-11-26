use super::*;

#[test]
fn terminal_handoffs_do_not_relaunch_hosted_or_native_children() {
    for preference in ["auto", "native", "wezterm", "missing-terminal"] {
        for tty in [false, true] {
            assert!(!should_launch_terminal(true, false, false, preference, tty));
            assert!(!should_launch_terminal(false, true, false, preference, tty));
        }
    }
    assert!(should_launch_terminal(false, false, false, "wezterm", true));
    for preference in ["auto", "native", "wezterm"] {
        for tty in [false, true] {
            assert!(!should_launch_terminal(false, false, true, preference, tty));
        }
    }
    assert!(should_launch_terminal(false, false, false, "auto", false));
    assert_eq!(
        should_launch_terminal(false, false, false, "auto", true),
        cfg!(windows)
    );
}

#[test]
fn terminal_handoff_resolves_paths_and_preserves_language_override_intent() {
    let context = windows::Context {
        executable: std::env::current_exe().unwrap(),
        home: std::env::temp_dir(),
        config: "relative config".into(),
        bin: "relative bin".into(),
        language: i18n::Language::Traditional,
    };
    let launch = windows::Launch::detached(
        windows::View::Logs,
        Some("selected-instance".into()),
        protocol::Kind::Core,
    );
    let args = terminal_arguments(&context, &launch, false).unwrap();
    assert!(!args.iter().any(|arg| arg == "--lang"));
    for (option, relative) in [
        ("--config-dir", &context.config),
        ("--bin-dir", &context.bin),
    ] {
        let value = args.windows(2).find(|pair| pair[0] == option).unwrap();
        assert_eq!(value[1], std::path::absolute(relative).unwrap());
    }
    for (option, value) in [
        ("--view", "logs"),
        ("--instance", "selected-instance"),
        ("--window-id", launch.window_id.as_deref().unwrap()),
    ] {
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == option && pair[1] == value));
    }
    let explicit = terminal_arguments(&context, &launch, true).unwrap();
    assert!(explicit
        .windows(2)
        .any(|pair| pair[0] == "--lang" && pair[1] == "zh-TW"));
}

#[test]
fn headless_flags_are_known_before_errors_but_option_values_are_not_flags() {
    let flags = |args: &[&str]| {
        headless_options(
            &args
                .iter()
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(flags(&[]), (false, false));
    assert_eq!(flags(&["--unknown", "--silent"]), (true, false));
    assert_eq!(
        flags(&["--silent", "--lang", "bad-language"]),
        (true, false)
    );
    assert_eq!(flags(&["--manager"]), (false, true));
    assert_eq!(flags(&["--silent", "--manager"]), (true, true));
    for option in [
        "--endpoint",
        "--lang",
        "--state-dir",
        "--config-dir",
        "--bin-dir",
        "--view",
        "--instance",
        "--core",
        "--window-id",
    ] {
        assert_eq!(flags(&[option, "--silent"]), (false, false), "{option}");
        assert_eq!(
            flags(&[option, "--manager", "--silent"]),
            (true, false),
            "{option}"
        );
    }
}

#[test]
fn silent_launch_cannot_accidentally_open_a_window() {
    let launch = windows::Launch::default();
    assert!(validate_silent_launch(false, false, false, false, &launch).is_ok());
    assert_eq!(
        validate_silent_launch(true, false, false, false, &launch).is_ok(),
        cfg!(any(windows, target_os = "macos", target_os = "linux"))
    );
    for (daemon, shutdown, console) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        assert!(validate_silent_launch(true, daemon, shutdown, console, &launch).is_err());
    }
    let detached = windows::Launch::detached(windows::View::Profiles, None, protocol::Kind::Core);
    assert!(validate_silent_launch(true, false, false, false, &detached).is_err());
}

#[cfg(unix)]
#[test]
fn silent_manager_gets_an_independent_session_without_process_group_conflicts() {
    let mut command = Command::new("/bin/sleep");
    command
        .arg("5")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_manager_background(&mut command, true);
    let mut child = command.spawn().unwrap();
    let pid = child.id();
    let (session, group, parent_session) =
        astra_platform::client_os::process::process_session_ids(pid);
    // Always reap the fixture before assertions; no test daemon is left behind.
    let _ = child.kill();
    child.wait().unwrap();
    assert_eq!(session, pid);
    assert_eq!(group, pid);
    assert_ne!(session, parent_session);
}

#[test]
fn server_default_view_is_primary_but_explicit_view_is_detached() {
    let mut primary = windows::Launch {
        kind: Some(protocol::Kind::Server),
        ..Default::default()
    };
    finish_launch(&mut primary, Some(protocol::Kind::Server), false);
    assert_eq!(primary.view, Some(windows::View::Profiles));
    assert!(primary.window_id.is_none());
    // The terminal receives this prepared default as an explicit --view;
    // it must retain the main window identity rather than allocate a new one.
    finish_launch(&mut primary, Some(protocol::Kind::Server), true);
    assert_eq!(primary.view, Some(windows::View::Profiles));
    assert!(primary.window_id.is_none());
    let mut detached = windows::Launch {
        view: Some(windows::View::Profiles),
        kind: Some(protocol::Kind::Server),
        ..Default::default()
    };
    finish_launch(&mut detached, Some(protocol::Kind::Server), false);
    assert!(detached.window_id.is_some());
    let existing = detached.window_id.clone();
    finish_launch(&mut detached, Some(protocol::Kind::Server), false);
    assert_eq!(detached.window_id, existing);
}

#[test]
fn resumed_primary_and_detached_windows_keep_the_same_session() {
    for id in [None, Some("existing-window".into())] {
        let mut launch = windows::Launch {
            view: Some(windows::View::Connections),
            kind: Some(protocol::Kind::Server),
            window_id: id.clone(),
            ..Default::default()
        };
        finish_launch(&mut launch, Some(protocol::Kind::Server), true);
        assert_eq!(launch.window_id, id);
        assert_eq!(launch.view, Some(windows::View::Connections));
    }
}
