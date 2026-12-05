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
            remedy: None,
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

#[test]
fn v8_node_sources_documents_and_bundle_roundtrip() {
    assert_eq!(VERSION, 8);
    assert_eq!(MAX_FRAME_BYTES, 8 * 1024 * 1024);

    let sources_query = Query::NodeSources {
        instance: "proxy".into(),
    };
    let encoded_sources = serde_json::to_value(&sources_query).unwrap();
    assert_eq!(encoded_sources["type"], "node_sources");
    assert!(matches!(
        serde_json::from_value::<Query>(encoded_sources).unwrap(),
        Query::NodeSources { instance } if instance == "proxy"
    ));

    let nodes_query_default: Query = serde_json::from_value(serde_json::json!({
        "type": "nodes_document",
        "data": { "instance": "proxy" }
    }))
    .unwrap();
    assert!(matches!(
        nodes_query_default,
        Query::NodesDocument { instance, path: None } if instance == "proxy"
    ));

    let nodes_query_path = Query::NodesDocument {
        instance: "proxy".into(),
        path: Some(PathBuf::from("nodes/extra.toml")),
    };
    let encoded_nodes_query = serde_json::to_value(&nodes_query_path).unwrap();
    assert_eq!(encoded_nodes_query["type"], "nodes_document");
    assert_eq!(encoded_nodes_query["data"]["path"], "nodes/extra.toml");

    let save_nodes = Command::SaveNodes {
        instance: "proxy".into(),
        path: None,
        original: None,
        text: "[[outbounds]]\ntag = 'n1'\nkind = 'socks5'\nserver = '127.0.0.1:1080'\n".into(),
    };
    let encoded_save_nodes = serde_json::to_value(&save_nodes).unwrap();
    assert_eq!(encoded_save_nodes["type"], "save_nodes");
    let decoded_save_nodes: Command = serde_json::from_value(encoded_save_nodes).unwrap();
    assert!(matches!(
        decoded_save_nodes,
        Command::SaveNodes { instance, path: None, original: None, .. } if instance == "proxy"
    ));

    let save_bundle = Command::SaveBundle {
        instance: "proxy".into(),
        files: vec![
            BundleFileWrite {
                scope: FileScope::Config,
                path: None,
                original: Some("old".into()),
                text: "new".into(),
            },
            BundleFileWrite {
                scope: FileScope::Nodes,
                path: Some(PathBuf::from("/tmp/proxy.nodes.toml")),
                original: None,
                text: "nodes".into(),
            },
            BundleFileWrite {
                scope: FileScope::Routing,
                path: None,
                original: Some("r1".into()),
                text: "r2".into(),
            },
        ],
    };
    let encoded_bundle = serde_json::to_value(&save_bundle).unwrap();
    assert_eq!(encoded_bundle["type"], "save_bundle");
    assert_eq!(encoded_bundle["data"]["files"][0]["scope"], "config");
    assert_eq!(encoded_bundle["data"]["files"][1]["scope"], "nodes");
    assert_eq!(encoded_bundle["data"]["files"][2]["scope"], "routing");
    let decoded_bundle: Command = serde_json::from_value(encoded_bundle).unwrap();
    assert!(matches!(decoded_bundle, Command::SaveBundle { files, .. } if files.len() == 3));

    let sources_reply = Response::success(
        "ns-1".into(),
        ResponseBody::NodeSources(vec![
            NodeSourceInfo {
                path: PathBuf::from("/tmp/proxy.nodes.toml"),
                relative_or_name: "proxy.nodes.toml".into(),
                kind: NodeSourceKind::Companion,
                exists: true,
                writable: true,
                outbound_count: 3,
                subscription_url: None,
            },
            NodeSourceInfo {
                path: PathBuf::from("/tmp/nodes/ext.toml"),
                relative_or_name: "nodes/ext.toml".into(),
                kind: NodeSourceKind::External,
                exists: true,
                writable: false,
                outbound_count: 5,
                subscription_url: Some("https://example.com/sub".into()),
            },
        ]),
    );
    let decoded_sources_reply: Response =
        serde_json::from_value(serde_json::to_value(&sources_reply).unwrap()).unwrap();
    assert!(matches!(
        decoded_sources_reply.result,
        Ok(ResponseBody::NodeSources(items))
            if items.len() == 2
                && items[0].kind == NodeSourceKind::Companion
                && items[0].subscription_url.is_none()
                && items[1].subscription_url.as_deref() == Some("https://example.com/sub")
    ));

    let legacy_source: NodeSourceInfo = serde_json::from_value(serde_json::json!({
        "path": "/tmp/legacy.nodes.toml",
        "relative_or_name": "legacy.nodes.toml",
        "kind": "companion",
        "exists": true,
        "writable": true,
        "outbound_count": 1
    }))
    .unwrap();
    assert_eq!(legacy_source.subscription_url, None);

    let nodes_doc_reply = Response::success(
        "nd-1".into(),
        ResponseBody::NodesDocument(NodesDocument {
            instance: "proxy".into(),
            path: PathBuf::from("/tmp/proxy.nodes.toml"),
            exists: false,
            writable: true,
            text: String::new(),
            revision: String::new(),
        }),
    );
    let decoded_nodes_doc: Response =
        serde_json::from_value(serde_json::to_value(&nodes_doc_reply).unwrap()).unwrap();
    assert!(matches!(
        decoded_nodes_doc.result,
        Ok(ResponseBody::NodesDocument(doc)) if !doc.exists && doc.writable && doc.instance == "proxy"
    ));

    let defaulted: InstanceDetails = serde_json::from_value(serde_json::json!({})).unwrap();
    assert_eq!(defaulted.control_socket, None);
    assert_eq!(defaulted.boot_id, None);

    let details = InstanceDetails {
        control_socket: Some(std::path::PathBuf::from("/tmp/proxy.sock")),
        boot_id: Some("boot-123".into()),
        ..Default::default()
    };
    let encoded_details = serde_json::to_value(&details).unwrap();
    let decoded_details: InstanceDetails = serde_json::from_value(encoded_details).unwrap();
    assert_eq!(
        decoded_details.control_socket,
        Some(std::path::PathBuf::from("/tmp/proxy.sock"))
    );
    assert_eq!(decoded_details.boot_id.as_deref(), Some("boot-123"));

    for (expected_status, outcome) in [
        (
            "started",
            StartOutcome::Started {
                message: "Started".into(),
            },
        ),
        (
            "config_regenerated",
            StartOutcome::ConfigRegenerated(Document {
                instance: "proxy".into(),
                path: std::path::PathBuf::from("/tmp/proxy.toml"),
                text: "mode = \"rule\"\n".into(),
                revision: "rev-1".into(),
            }),
        ),
        (
            "stale_session",
            StartOutcome::StaleSession {
                message: "Use Force start".into(),
            },
        ),
    ] {
        let response = Response::success("start-1".into(), ResponseBody::StartOutcome(outcome));
        let encoded = serde_json::to_value(&response).unwrap();
        assert_eq!(encoded["result"]["Ok"]["type"], "start_outcome");
        assert_eq!(encoded["result"]["Ok"]["data"]["status"], expected_status);
        let decoded: Response = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.version, VERSION);
        assert!(matches!(decoded.result, Ok(ResponseBody::StartOutcome(_))));
    }
}

#[test]
fn removed_v5_wire_variants_fail_to_deserialize() {
    for legacy_query in [
        serde_json::json!({"type": "agents"}),
        serde_json::json!({"type": "capabilities", "data": {"instance": "proxy"}}),
        serde_json::json!({"type": "running_processes", "data": {"instance": "proxy"}}),
        serde_json::json!({"type": "logs", "data": {"instance": "proxy"}}),
        serde_json::json!({"type": "log_chunk", "data": {"instance": "proxy", "session_id": null, "cursor": null, "limit": 64}}),
        serde_json::json!({"type": "log_sessions", "data": {"instance": "proxy"}}),
        serde_json::json!({"type": "tasks"}),
        serde_json::json!({"type": "events", "data": {"after_seq": 0, "limit": 10}}),
        serde_json::json!({"type": "runtime", "data": {"instance": "proxy"}}),
        serde_json::json!({"type": "monitor", "data": {"instance": "proxy"}}),
        serde_json::json!({"type": "fake_ip_lookup", "data": {"instance": "proxy", "addresses": []}}),
    ] {
        assert!(
            serde_json::from_value::<Query>(legacy_query.clone()).is_err(),
            "expected removed query to fail: {legacy_query}"
        );
    }

    for legacy_command in [
        serde_json::json!({"type": "prepare_config", "data": {"instance": "proxy"}}),
        serde_json::json!({"type": "explain_route", "data": {"instance": "proxy", "request": {}}}),
        serde_json::json!({"type": "runtime", "data": {"instance": "proxy", "command": {}}}),
    ] {
        assert!(
            serde_json::from_value::<Command>(legacy_command.clone()).is_err(),
            "expected removed command to fail: {legacy_command}"
        );
    }

    for legacy_response in [
        serde_json::json!({"type": "agents", "data": []}),
        serde_json::json!({"type": "capabilities", "data": []}),
        serde_json::json!({"type": "running_processes", "data": {"programs": [], "truncated": false}}),
        serde_json::json!({"type": "logs", "data": {"text": ""}}),
        serde_json::json!({"type": "log_chunk", "data": {"type": "waiting"}}),
        serde_json::json!({"type": "log_sessions", "data": []}),
        serde_json::json!({"type": "tasks", "data": []}),
        serde_json::json!({"type": "events", "data": {"events": [], "latest_seq": 0}}),
        serde_json::json!({"type": "runtime", "data": {"kind": "client", "snapshot": {}}}),
        serde_json::json!({"type": "monitor", "data": {}}),
        serde_json::json!({"type": "route_explanation", "data": {}}),
        serde_json::json!({"type": "fake_ip_lookup", "data": {}}),
    ] {
        assert!(
            serde_json::from_value::<ResponseBody>(legacy_response.clone()).is_err(),
            "expected removed response to fail: {legacy_response}"
        );
    }
}

#[test]
fn v8_remedies_takeover_events_and_commands_roundtrip() {
    let err = Response::error_with_remedy(
        "err-1".into(),
        ErrorCode::Conflict,
        "port 7890 occupied",
        Remedy::ReallocatePort {
            instance: "Home-Daily".into(),
            listener: "mixed".into(),
            occupied_port: 7890,
            suggested_port: 7891,
            occupant_name: Some("other-app".into()),
            occupant_pid: Some(2231),
        },
    );
    let encoded_err = serde_json::to_value(&err).unwrap();
    assert_eq!(
        encoded_err["result"]["Err"]["remedy"]["kind"],
        "reallocate_port"
    );
    assert_eq!(
        encoded_err["result"]["Err"]["remedy"]["suggested_port"],
        7891
    );
    let decoded_err: Response = serde_json::from_value(encoded_err).unwrap();
    assert!(matches!(
        decoded_err.result,
        Err(ApiError {
            remedy: Some(Remedy::ReallocatePort {
                occupied_port: 7890,
                suggested_port: 7891,
                ..
            }),
            ..
        })
    ));

    let events_q = Query::Events {
        cursor: 42,
        wait_ms: 15_000,
    };
    let encoded_q = serde_json::to_value(&events_q).unwrap();
    assert_eq!(encoded_q["data"]["cursor"], 42);
    assert_eq!(encoded_q["data"]["wait_ms"], 15_000);
    assert!(matches!(
        serde_json::from_value::<Query>(encoded_q).unwrap(),
        Query::Events {
            cursor: 42,
            wait_ms: 15_000
        }
    ));

    let connect_cmd = Command::Connect {
        instance: "Home-Daily".into(),
        takeover: Some(InboundTakeover {
            system_proxy: true,
            tun: true,
            allow_lan: false,
        }),
        force: false,
    };
    let decoded_connect: Command =
        serde_json::from_value(serde_json::to_value(&connect_cmd).unwrap()).unwrap();
    assert!(matches!(
        decoded_connect,
        Command::Connect {
            instance,
            takeover: Some(InboundTakeover {
                system_proxy: true,
                tun: true,
                allow_lan: false
            }),
            force: false
        } if instance == "Home-Daily"
    ));

    let add_rule = Command::AddRule {
        instance: "Home-Daily".into(),
        rule: RuleSpec {
            kind: "domain_suffix".into(),
            value: "example.net".into(),
            action: "proxy:PROXY".into(),
        },
        position: Some(0),
    };
    let decoded_rule: Command =
        serde_json::from_value(serde_json::to_value(&add_rule).unwrap()).unwrap();
    assert!(matches!(
        decoded_rule,
        Command::AddRule { position: Some(0), .. }
    ));

    let batch = ResponseBody::Events(EventBatch {
        events: vec![Event {
            sequence: 7,
            operation_id: Some("op-7".into()),
            kind: "profile_state".into(),
            message: "connected".into(),
            payload: Some(EventPayload::ProfileState {
                instance: "Home-Daily".into(),
                state: "running".into(),
            }),
            timestamp_ms: 1_700_000_000_000,
        }],
        cursor: 7,
        resync_required: false,
    });
    let encoded_batch = serde_json::to_value(&batch).unwrap();
    assert_eq!(encoded_batch["data"]["cursor"], 7);
    assert_eq!(encoded_batch["data"]["events"][0]["sequence"], 7);
    assert_eq!(
        encoded_batch["data"]["events"][0]["timestamp_ms"],
        1_700_000_000_000u64
    );
}
