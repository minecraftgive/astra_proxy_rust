use super::*;

#[test]
fn diagnostics_result_applies_without_entering_a_tokio_runtime() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut client = Client::new(Kind::Core);
    let action = Action::Diagnostics("proxy".into());
    let input = OperationInput::capture(&client);
    let result = runtime.block_on(perform(
        std::path::Path::new("/astra-test-missing-manager"),
        input,
        action.clone(),
        None,
    ));
    // This is the GPUI-side boundary: application must only install the model,
    // never spawn Tokio work on a thread without an entered Tokio executor.
    assert!(tokio::runtime::Handle::try_current().is_err());
    client.apply_operation(
        result,
        &action,
        ApplyContext {
            same: true,
            log_target_current: true,
            background: true,
        },
    );
    assert_eq!(client.overlays.diagnostics.as_ref().unwrap().name, "proxy");
}

#[test]
fn stale_diagnostics_result_does_not_open_a_view() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut client = Client::new(Kind::Core);
    let action = Action::Diagnostics("proxy".into());
    let result = runtime.block_on(perform(
        std::path::Path::new("/astra-test-missing-manager"),
        OperationInput::capture(&client),
        action.clone(),
        None,
    ));
    client.apply_operation(
        result,
        &action,
        ApplyContext {
            same: false,
            log_target_current: true,
            background: true,
        },
    );
    assert!(client.overlays.diagnostics.is_none());
}

#[test]
fn start_outcome_handles_started_regenerated_config_and_stale_session() {
    use astra_ipc::management::v2 as v;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let fixture = crate::client::import::tests::Fixture::new();
    let socket = fixture.0.join("start-outcome.sock");
    let _guard = runtime.enter();
    let listener = astra_platform::platform::LocalListener::bind(&socket).unwrap();

    let server = runtime.spawn(async move {
        let outcomes = [
            v::StartOutcome::Started {
                message: "Started directly".into(),
            },
            v::StartOutcome::ConfigRegenerated(v::Document {
                instance: "proxy".into(),
                path: PathBuf::from("proxy.toml"),
                text: "auto_start = true\n".into(),
                revision: "rev-1".into(),
                kind: astra_model::CoreKind::Core,
            }),
            v::StartOutcome::StaleSession {
                message: "Stale PID present".into(),
            },
        ];
        for outcome in outcomes {
            let (mut stream, _) = listener.accept().await.unwrap();
            let req: v::Request = astra_ipc::management::client::receive(&mut stream)
                .await
                .unwrap();
            assert!(matches!(
                req.body,
                v::RequestBody::Execute {
                    command: v::Command::Start { ref instance },
                    ..
                } if instance == "proxy"
            ));
            astra_ipc::management::client::send(
                &mut stream,
                &v::Response::success(req.id, v::ResponseBody::StartOutcome(outcome)),
            )
            .await
            .unwrap();
        }
    });

    let ctx = ApplyContext {
        same: true,
        log_target_current: true,
        background: false,
    };
    let action = Action::Start("proxy".into());

    // 1. Started
    let mut client = Client::new(Kind::Core);
    let result = runtime.block_on(perform(
        &socket,
        OperationInput::capture(&client),
        action.clone(),
        None,
    ));
    apply_operation(&mut client, result, &action, ctx);
    assert_eq!(client.message, "Started directly");
    assert!(!client.overlays.operation_failed);

    // 2. ConfigRegenerated -> opens editor with regenerated text
    let mut client = Client::new(Kind::Core);
    let result = runtime.block_on(perform(
        &socket,
        OperationInput::capture(&client),
        action.clone(),
        None,
    ));
    apply_operation(&mut client, result, &action, ctx);
    assert_eq!(client.message, "Review configuration · Ctrl-S save");
    assert_eq!(
        client.editor.as_ref().unwrap().text(),
        "auto_start = true\n"
    );

    // 3. StaleSession -> opens Prompt::ForceStart
    let mut client = Client::new(Kind::Core);
    let result = runtime.block_on(perform(
        &socket,
        OperationInput::capture(&client),
        action.clone(),
        None,
    ));
    apply_operation(&mut client, result, &action, ctx);
    assert!(matches!(&client.prompt, Some(Prompt::ForceStart(name)) if name == "proxy"));

    runtime.block_on(server).unwrap();
}
