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
    assert_eq!(decoded.agent.name, "Local host");
    assert_eq!(decoded.state_dir, PathBuf::from("state"));

    let minimal: ManagerConfig =
        toml::from_str("[storage]\nstate_dir = 'state'\nconfig_dir = 'config'\nbin_dir = 'bin'\n")
            .unwrap();
    assert!(minimal.validate().is_ok());
    assert_eq!(minimal.agent.id, "local");
}

#[test]
fn unrecognized_deployment_is_not_silently_reset() {
    assert!(toml::from_str::<ManagerConfig>("role='agent'\nmode='agent'\n").is_err());
    assert!(toml::from_str::<ManagerConfig>(
        "role='controller'\n[storage]\nstate_dir='state'\nconfig_dir='config'\nbin_dir='bin'\n"
    )
    .is_err());
}
