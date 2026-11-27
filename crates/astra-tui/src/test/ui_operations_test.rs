use super::*;

#[tokio::test]
async fn force_start_skips_configuration_preparation_that_blocks_unverified_sessions() {
    use astra_ipc::management::v2 as v;
    let fixture = crate::import::tests::Fixture::new();
    let socket = fixture.0.join("management.sock");
    let listener = astra_platform::platform::LocalListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let mut peers = tokio::task::JoinSet::new();
        loop {
            let (mut stream, _) = tokio::select! {
                peer = listener.accept() => peer.unwrap(),
                completed = peers.join_next(), if !peers.is_empty() => {
                    completed.unwrap().unwrap();
                    continue;
                }
            };
            peers.spawn(async move {
                let request: v::Request = astra_ipc::management::client::receive(&mut stream)
                    .await
                    .unwrap();
                let response = match &request.body {
                    v::RequestBody::Execute {
                        command: v::Command::ForceStart { instance },
                        ..
                    } if instance == "proxy" => v::ResponseBody::Done {
                        message: "Started after replacing previous session".into(),
                    },
                    other => panic!("Force start must reach the manager without preparing the blocked instance: {other:?}"),
                };
                test_rpc::reply(stream, request, response).await;
            });
        }
    });
    let ui = Ui::new(Kind::Core);
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        perform(
            &socket,
            OperationInput::capture(&ui),
            Action::ForceStart("proxy".into()),
            Some((Prompt::ForceStart("proxy".into()), "yes".into())),
        ),
    )
    .await;
    server.abort();
    let server_result = server.await;
    assert!(server_result.unwrap_err().is_cancelled());
    let result = result.unwrap();
    assert!(
        matches!(result, JobResult::Done { .. }),
        "{}",
        result.message()
    );
    astra_platform::platform::remove_socket(&socket);
}

#[tokio::test]
async fn server_logs_read_local_files_without_requesting_capture_control() {
    let fixture = crate::import::tests::Fixture::new();
    let socket = fixture.0.join("management.sock");
    let log_dir = fixture.0.join("logs").join("server-edge");
    std::fs::create_dir_all(&log_dir).unwrap();
    std::fs::write(
        log_dir.join("20260101T000000.000Z.log"),
        "INFO server started\n",
    )
    .unwrap();
    let mut ui = Ui::new(Kind::Core);
    ui.client.state_dir = fixture.0.clone();
    // The target kind wins even when a server's log is opened from the
    // client perspective or a detached log window.
    ui.kind = Kind::Core;
    ui.rows.push(Row {
        instance: Instance {
            name: "edge".into(),
            kind: Kind::Server,
            config: fixture.0.join("server.toml"),
        },
        pid: None,
        state: "Stopped".into(),
        uptime: 0,
        changed: false,
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        let result = perform(
            &socket,
            OperationInput::capture(&ui),
            Action::Logs("edge".into()),
            None,
        )
        .await;
        let JobResult::Logs(mut viewer) = result else {
            panic!("Server log viewer did not open: {}", result.message());
        };
        assert!(!viewer.capture_supported);
        assert!(viewer
            .source
            .ends_with("logs/server-edge/20260101T000000.000Z.log"));
        loop {
            assert!(viewer.poll().is_none());
            if viewer
                .records
                .iter()
                .any(|r| r.text.contains("INFO server started"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(matches!(
            viewer.key(event::KeyEvent::new(KeyCode::Char('L'), KeyModifiers::NONE)),
            logs::Command::None
        ));
        assert!(viewer.browsing());
        viewer.stop();
    })
    .await
    .unwrap();
}

#[test]
fn late_document_is_cached_without_replacing_a_newer_view_or_save_baseline() {
    let mut ui = Ui::new(Kind::Core);
    ui.editor = Some(Editor::new("proxy".into(), "auto_start=true\n".into()).with_kind(Kind::Core));
    ui.remember_draft();
    let prepared = OperationInput::capture(&ui)
        .prepare("proxy".into(), "auto_start=true\n# external\n".into());
    ui.editor.as_mut().unwrap().original = "auto_start=true\n# newly saved\n".into();
    merge_observation(&mut ui, &prepared);
    assert!(!ui.drafts.values().next().unwrap().conflict);
    let newer = ui.editor.as_ref().unwrap().original.clone();
    ui.apply_operation(
        JobResult::Document {
            prepared,
            binding: None,
        },
        &Action::Read("proxy".into()),
        ApplyContext {
            same: false,
            log_target_current: true,
            background: true,
        },
    );
    assert_eq!(ui.editor.as_ref().unwrap().original, newer);
    assert!(ui.overlays.ready_editors.contains_key("proxy"));
    ui.apply_operation(
        JobResult::Done {
            message: "saved".into(),
            rows: None,
            quit: false,
        },
        &Action::Save {
            name: "proxy".into(),
            original: "auto_start=true\n".into(),
            text: "auto_start=false\n".into(),
        },
        ApplyContext {
            same: true,
            log_target_current: true,
            background: true,
        },
    );
    assert_eq!(ui.editor.as_ref().unwrap().original, newer);
}
