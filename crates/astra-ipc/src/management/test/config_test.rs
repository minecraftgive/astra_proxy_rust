use super::*;

#[test]
fn deployment_round_trip_and_safe_defaults() {
    let original = ManagerConfig::default();
    let encoded = toml::to_string(&original).unwrap();
    assert!(encoded.contains("[storage]"));
    assert!(encoded.contains("[agent]"));
    let decoded: ManagerConfig = toml::from_str(&encoded).unwrap();
    assert!(decoded.validate().is_ok());
    assert_eq!(decoded.agent.id, "local");
    assert_eq!(decoded.state_dir, PathBuf::from("state"));

    let minimal: ManagerConfig =
        toml::from_str("[storage]\nstate_dir = 'state'\nconfig_dir = 'config'\nbin_dir = 'bin'\n")
            .unwrap();
    assert!(minimal.validate().is_ok());
    assert_eq!(minimal.agent.id, "local");
}

#[test]
fn shipped_example_loads_with_derived_endpoint() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/manager-agent.example.toml");
    let config = ManagerConfig::load(&path).unwrap();
    assert_eq!(config.agent.id, "node-a");
    assert_eq!(
        config.endpoint(),
        path.parent()
            .unwrap()
            .join("../runtime/agent/management.sock")
    );
}

#[test]
fn canonical_deployment_rejects_unconverted_fields() {
    let source = "[storage]\nstate_dir='state'\nconfig_dir='config'\nbin_dir='bin'\n";
    let read = |fields: &str| toml::from_str::<ManagerConfig>(&format!("{source}{fields}"));
    for fields in [
        "[agent]\nid='remote'\nname='Node'",
        "[agent]\nid='remote'\nalias='Node'",
        "[limits]\nupload_bytes=256",
        "[limits]\nupload_bytes=0",
        "[limits]\nupload_bytes=4294967297",
        "[limits]\nupload_limit=256",
    ] {
        assert!(read(fields).is_err(), "{fields}");
    }
}

#[test]
fn unrecognized_deployment_is_not_silently_reset() {
    assert!(toml::from_str::<ManagerConfig>("role='agent'\nmode='agent'\n").is_err());
    assert!(toml::from_str::<ManagerConfig>(
        "role='controller'\n[storage]\nstate_dir='state'\nconfig_dir='config'\nbin_dir='bin'\n"
    )
    .is_err());
}
