use super::*;
#[test]
fn future_document_commands_and_schema_fields_are_rejected() {
    for text in [
        r#"{"command":"future_edit","path":[]}"#,
        r#"{"command":"append_entry","path":[],"future_option":true}"#,
    ] {
        assert!(serde_json::from_str::<EditCommand>(text).is_err());
    }
    let schema = r#"{"core":"core","path":[],"collection":false,"rows":[],"future_option":true}"#;
    assert!(serde_json::from_str::<Schema>(schema).is_err());
    assert!(serde_json::from_str::<EditCommand>(r#"{"command":"append_entry","path":[]}"#).is_ok());
}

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
