use super::*;

#[test]
fn save_config_command_roundtrips_through_request_and_json() {
    let expected = serde_json::json!({
        "type": "save_config",
        "data": {
            "instance": "proxy",
            "original": "mode = \"rule\"\n",
            "text": "mode = \"global\"\n",
        }
    });
    let command = Command::SaveConfig {
        instance: "proxy".into(),
        original: "mode = \"rule\"\n".into(),
        text: "mode = \"global\"\n".into(),
    };
    let encoded_command = serde_json::to_value(&command).unwrap();
    assert_eq!(encoded_command, expected);

    let decoded_command: Command = serde_json::from_value(encoded_command).unwrap();
    match decoded_command {
        Command::SaveConfig {
            instance,
            original,
            text,
        } => {
            assert_eq!(instance, "proxy");
            assert_eq!(original, "mode = \"rule\"\n");
            assert_eq!(text, "mode = \"global\"\n");
        }
        other => panic!("unexpected command: {other:?}"),
    }

    let request = Request::new(
        "save-1",
        RequestBody::Execute {
            operation_id: "op-save-1".into(),
            command,
        },
    );
    let encoded_request = serde_json::to_value(&request).unwrap();
    assert_eq!(encoded_request["version"], serde_json::json!(VERSION));
    assert_eq!(encoded_request["id"], "save-1");
    assert_eq!(encoded_request["body"]["type"], "execute");
    assert_eq!(encoded_request["body"]["data"]["operation_id"], "op-save-1");
    assert_eq!(encoded_request["body"]["data"]["command"], expected);

    let decoded_request: Request = serde_json::from_value(encoded_request).unwrap();
    assert_eq!(decoded_request.version, VERSION);
    assert_eq!(decoded_request.id, "save-1");
    match decoded_request.body {
        RequestBody::Execute {
            operation_id,
            command:
                Command::SaveConfig {
                    instance,
                    original,
                    text,
                },
        } => {
            assert_eq!(operation_id, "op-save-1");
            assert_eq!(instance, "proxy");
            assert_eq!(original, "mode = \"rule\"\n");
            assert_eq!(text, "mode = \"global\"\n");
        }
        other => panic!("unexpected request body: {other:?}"),
    }
}

#[test]
fn save_outcome_responses_roundtrip_for_success_and_error_details() {
    let success = Response::success(
        "save-1".into(),
        ResponseBody::SaveOutcome(SaveOutcome {
            state: SaveState::Applied,
            disk_saved: Some(true),
            runtime_applied: Some(true),
            recovery: None,
            operation_id: "op-save-1".into(),
            message: "saved and applied".into(),
        }),
    );
    let encoded_success = serde_json::to_value(&success).unwrap();
    assert_eq!(encoded_success["result"]["Ok"]["type"], "save_outcome");
    let decoded_success: Response = serde_json::from_value(encoded_success).unwrap();
    assert_eq!(decoded_success.version, VERSION);
    assert_eq!(decoded_success.id, "save-1");
    match decoded_success.result {
        Ok(ResponseBody::SaveOutcome(outcome)) => {
            assert!(matches!(outcome.state, SaveState::Applied));
            assert_eq!(outcome.disk_saved, Some(true));
            assert_eq!(outcome.runtime_applied, Some(true));
            assert_eq!(outcome.recovery, None);
            assert_eq!(outcome.operation_id, "op-save-1");
            assert_eq!(outcome.message, "saved and applied");
        }
        other => panic!("unexpected response result: {other:?}"),
    }

    let failure = Response {
        version: VERSION,
        id: "save-2".into(),
        result: Err(ApiError {
            code: ErrorCode::Conflict,
            message: "config changed on disk".into(),
            details: Some(SaveOutcome {
                state: SaveState::Rejected,
                disk_saved: Some(false),
                runtime_applied: Some(false),
                recovery: None,
                operation_id: "op-save-2".into(),
                message: "config changed on disk".into(),
            }),
        }),
    };
    let encoded_failure = serde_json::to_value(&failure).unwrap();
    assert_eq!(
        encoded_failure["result"]["Err"]["details"]["state"],
        "rejected"
    );
    let decoded_failure: Response = serde_json::from_value(encoded_failure).unwrap();
    assert_eq!(decoded_failure.version, VERSION);
    assert_eq!(decoded_failure.id, "save-2");
    match decoded_failure.result {
        Err(error) => {
            assert!(matches!(error.code, ErrorCode::Conflict));
            assert_eq!(error.message, "config changed on disk");
            let details = error.details.expect("save failure details");
            assert!(matches!(details.state, SaveState::Rejected));
            assert_eq!(details.disk_saved, Some(false));
            assert_eq!(details.runtime_applied, Some(false));
            assert_eq!(details.operation_id, "op-save-2");
        }
        other => panic!("unexpected failure response: {other:?}"),
    }
}

#[test]
fn removed_draft_wire_variants_fail_to_deserialize() {
    let legacy_request = serde_json::json!({
        "type": "drafts",
        "data": {
            "type": "open",
            "data": {
                "instance": "proxy",
                "draft_id": "d-1"
            }
        }
    });
    assert!(serde_json::from_value::<RequestBody>(legacy_request).is_err());

    let legacy_response = serde_json::json!({
        "type": "draft",
        "data": {
            "id": "d-1"
        }
    });
    assert!(serde_json::from_value::<ResponseBody>(legacy_response).is_err());
}
