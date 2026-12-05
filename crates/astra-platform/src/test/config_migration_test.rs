use super::*;

#[test]
fn current_profiles_borrow_source_without_invoking_converter() {
    let source = "# [subscription]\r\n[egress]\r\ninterface = 'auto'\r\n[tun]\r\nmtu = 1500\r\n";
    assert!(matches!(core(source).unwrap(), Cow::Borrowed(text) if text == source));
    assert!(matches!(
        manager("[unrelated.agent]\nname='keep'").unwrap(),
        Cow::Borrowed(_)
    ));
}

#[test]
fn recognizes_only_legacy_field_paths() {
    for source in [
        "subscription = {}",
        "tun = {auto_interface=false}",
        "tun.\"auto_interfac\\u0065\"=true",
        "tun.interface='en0'",
        "tun.auto_gateway=true",
        "tun.gateway='192.168.1.1'",
        "tun.gateway6='fe80::1'",
    ] {
        assert!(Kind::Core.legacy(&toml::from_str(source).unwrap()), "{source}");
    }
    for source in [
        "role='agent'",
        "[web]",
        "[upstream]",
        "agent.name='local'",
        "limits.upload_bytes=1",
    ] {
        assert!(Kind::Manager.legacy(&toml::from_str(source).unwrap()));
    }
    let oversized = format!("subscription={{}}\n#{}", "x".repeat(DOCUMENT_LIMIT));
    assert!(core(&oversized)
        .unwrap_err()
        .to_string()
        .contains("exceeds 1 MiB"));
    let error = core("password = 'SENSITIVE' ?").unwrap_err();
    assert!(format!("{error:#}").contains("invalid configuration TOML"));
    assert!(!format!("{error:#}").contains("SENSITIVE"));
}

#[test]
fn locates_converter_next_to_packaged_apps_or_test_profile() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("debug");
    let hash = "0123456789abcdef";
    let harness = crate::platform::executable(&format!("astra_core-{hash}"));
    let name = crate::platform::executable("astra-convert");
    let deep = profile.join("build/astra-core").join(hash).join("out");
    assert_eq!(
        converter_path(&deep.join(&harness)).unwrap(),
        profile.join(&name)
    );
    assert_eq!(
        converter_path(&profile.join("deps").join(&harness)).unwrap(),
        profile.join(&name)
    );
    // A normal installation is confined to the executable's directory even
    // if its directory name happens to resemble a Cargo test layout.
    assert_eq!(
        converter_path(&deep.join("astra-core.exe")).unwrap(),
        deep.join(&name)
    );
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join(&name), b"adjacent").unwrap();
    assert_eq!(
        converter_path(&deep.join(harness)).unwrap(),
        deep.join(&name)
    );
}
