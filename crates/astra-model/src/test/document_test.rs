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
