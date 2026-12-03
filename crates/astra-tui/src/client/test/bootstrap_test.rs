use super::*;
fn parse(args: &[&str]) -> Result<Options> {
    Options::parse(None, args.iter().map(|s| (*s).to_owned()))
}
#[test]
fn desktop_and_terminal_share_launch_options() {
    let options = parse(&[
        "--core",
        "server",
        "--view",
        "profiles",
        "--instance",
        "one",
        "--endpoint",
        "/tmp/test.sock",
    ])
    .unwrap();
    assert_eq!(options.launch.kind, Some(protocol::Kind::Server));
    assert_eq!(options.launch.view, Some(windows::View::Profiles));
    assert_eq!(options.launch.instance.as_deref(), Some("one"));
    assert_eq!(
        options.endpoint.as_deref(),
        Some(std::path::Path::new("/tmp/test.sock"))
    );
}
#[test]
fn conflicting_silent_launch_options_are_rejected() {
    assert!(parse(&["--silent", "--view", "logs"]).is_err());
    assert!(parse(&["--silent", "--manager"]).is_err());
    assert!(parse(&["--silent", "--shutdown"]).is_err());
}
#[test]
fn server_default_is_a_primary_profiles_window() {
    let options = Options::parse(Some(protocol::Kind::Server), Vec::<String>::new()).unwrap();
    assert_eq!(options.launch.view, Some(windows::View::Profiles));
}

#[test]
fn manager_executable_returns_self() {
    let exe = PathBuf::from("/opt/astra/astra-tui");
    assert_eq!(manager_executable(&exe), exe);
}
