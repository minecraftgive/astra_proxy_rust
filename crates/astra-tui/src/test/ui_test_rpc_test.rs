//! Test peers speak the same framed v2 protocol as production frontends.
use astra_ipc::management::{
    client::{receive, send},
    v2::*,
};
use astra_platform::platform::{LocalListener, LocalStream};

pub(super) async fn next(listener: &LocalListener) -> (LocalStream, Request) {
    let (mut stream, _) = listener.accept().await.unwrap();
    let request = receive(&mut stream).await.unwrap();
    (stream, request)
}
pub(super) async fn reply(mut stream: LocalStream, request: Request, body: ResponseBody) {
    send(&mut stream, &Response::success(request.id, body))
        .await
        .unwrap();
}
pub(super) async fn error(mut stream: LocalStream, request: Request, message: &str) {
    send(
        &mut stream,
        &Response::error(request.id, ErrorCode::Conflict, message),
    )
    .await
    .unwrap();
}
pub(super) async fn save_error(
    mut stream: LocalStream,
    request: Request,
    code: ErrorCode,
    outcome: SaveOutcome,
) {
    send(
        &mut stream,
        &Response {
            version: VERSION,
            id: request.id,
            result: Err(ApiError {
                code,
                message: outcome.message.clone(),
                details: Some(outcome),
            }),
        },
    )
    .await
    .unwrap();
}
pub(super) fn save_outcome(message: &str) -> SaveOutcome {
    SaveOutcome {
        state: SaveState::Applied,
        disk_saved: Some(true),
        runtime_applied: Some(true),
        recovery: None,
        operation_id: "op".into(),
        message: message.into(),
    }
}
pub(super) async fn save_request(
    listener: &LocalListener,
    original: &str,
    text: &str,
) -> (LocalStream, Request) {
    loop {
        let (stream, request) = next(listener).await;
        if matches!(request.body, RequestBody::Query(Query::Events { .. })) {
            reply(
                stream,
                request,
                ResponseBody::Events(EventBatch {
                    events: vec![],
                    cursor: "0".into(),
                    resync_required: false,
                }),
            )
            .await;
            continue;
        }
        assert!(
            matches!(
                &request.body,
                RequestBody::Execute {
                    command: Command::SaveConfig {
                        original: actual_original,
                        text: actual_text,
                        ..
                    },
                    ..
                } if actual_original == original && actual_text == text
            ),
            "expected SaveConfig request, got {:?}",
            request.body
        );
        return (stream, request);
    }
}

#[tokio::test]
async fn save_request_handles_save_config_and_save_outcome() {
    let fixture = crate::client::import::tests::Fixture::new();
    let socket = fixture.0.join("rpc-save-ok.sock");
    let listener = LocalListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (stream, request) = save_request(&listener, "orig", "edited").await;
        assert!(matches!(
            &request.body,
            RequestBody::Execute {
                command: Command::SaveConfig { instance, .. },
                ..
            } if instance == "proxy"
        ));
        reply(
            stream,
            request,
            ResponseBody::SaveOutcome(save_outcome("Saved directly")),
        )
        .await;
    });
    let message = crate::client::protocol::save_document(
        &socket,
        "proxy".into(),
        "orig".into(),
        "edited".into(),
    )
    .await
    .unwrap();
    assert_eq!(message, "Saved directly");
    server.await.unwrap();
    astra_platform::platform::remove_socket(&socket);
}

#[tokio::test]
async fn save_request_surfaces_conflict_error_with_save_outcome_details() {
    let fixture = crate::client::import::tests::Fixture::new();
    let socket = fixture.0.join("rpc-save-conflict.sock");
    let listener = LocalListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (stream, request) = save_request(&listener, "orig", "edited").await;
        let mut outcome = save_outcome("File changed on disk; reopen before editing");
        outcome.state = SaveState::Rejected;
        outcome.disk_saved = Some(false);
        outcome.runtime_applied = Some(false);
        save_error(stream, request, ErrorCode::Conflict, outcome).await;
    });
    let err = crate::client::protocol::save_document(
        &socket,
        "proxy".into(),
        "orig".into(),
        "edited".into(),
    )
    .await
    .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("Conflict"), "{text}");
    assert!(
        text.contains("File changed on disk; reopen before editing"),
        "{text}"
    );
    server.await.unwrap();
    astra_platform::platform::remove_socket(&socket);
}
