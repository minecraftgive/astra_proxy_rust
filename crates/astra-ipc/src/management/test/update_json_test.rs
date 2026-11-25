#[test]
fn v2_preserves_large_timestamps_and_normal_version_numbers() {
    let status = crate::management::updates::UpdateStatus {
        observed_at_ms: u64::MAX,
        operation: Some(crate::management::updates::UpdateOperation {
            request: crate::management::updates::UpdateRequest::new(
                crate::management::updates::UpdateIntent::Stage {
                    package: std::path::PathBuf::from("package.zip"),
                },
            ),
            phase: crate::management::updates::UpdatePhase::Staged,
            target_directory: None,
            release_id: Some("rel-1".into()),
            pending_record_saved: true,
            error: None,
            updated_at_ms: u64::MAX - 1,
        }),
        ..Default::default()
    };
    let response = crate::management::v2::ResponseBody::UpdateStatus(Box::new(status));
    let json = serde_json::to_value(&response).unwrap();
    assert_eq!(json["data"]["observed_at_ms"], u64::MAX.to_string());
    assert_eq!(
        json["data"]["operation"]["updated_at_ms"],
        (u64::MAX - 1).to_string()
    );
    assert_eq!(json["data"]["schema_version"], 1);
    let crate::management::v2::ResponseBody::UpdateStatus(decoded) =
        serde_json::from_value(json).unwrap()
    else {
        panic!()
    };
    assert_eq!(decoded.observed_at_ms, u64::MAX);
    assert_eq!(decoded.operation.unwrap().updated_at_ms, u64::MAX - 1);
}
