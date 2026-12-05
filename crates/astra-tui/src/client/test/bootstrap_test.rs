use super::*;
fn parse(args: &[&str]) -> Result<Options> {
    Options::parse(args.iter().map(|s| (*s).to_owned()))
}
#[test]
fn desktop_and_terminal_share_launch_options() {
    let options = parse(&[
        "--view",
        "profiles",
        "--instance",
        "one",
        "--endpoint",
        "/tmp/test.sock",
    ])
    .unwrap();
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
fn default_launch_has_no_forced_view_override() {
    let options = Options::parse(Vec::<String>::new()).unwrap();
    assert_eq!(options.launch.view, None);
}

#[test]
fn manager_executable_returns_self() {
    let exe = PathBuf::from("/opt/astra/astra-tui");
    assert_eq!(manager_executable(&exe), exe);
}
