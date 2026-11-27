use super::*;

#[test]
fn bridge_preserves_protocol_and_transport_failures() {
    assert_eq!(
        io_failure(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "bad frame"
        ))
        .0,
        CoreQueryStatus::ProtocolError
    );
    assert_eq!(
        io_failure(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "closed"
        ))
        .0,
        CoreQueryStatus::CommunicationError
    );
}

#[tokio::test]
async fn read_only_core_bridge_maps_unknown_instance_without_creating_tasks() {
    let root = tempfile::tempdir().unwrap();
    let agent = AgentService::new(ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().join("absent"),
        ..Default::default()
    })
    .unwrap();
    let _mutation = agent.mutation.lock().await;
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        agent.handle(Request::new(
            "core",
            RequestBody::Query(Query::NetworkCore {
                instance: "unknown-instance".into(),
            }),
        )),
    )
    .await
    .unwrap();
    let Ok(ResponseBody::NetworkCore(reply)) = response.result else {
        panic!("Expected typed core reply")
    };
    assert_eq!(reply.status, CoreQueryStatus::CommunicationError);
    assert!(reply.identity.is_none());
    assert!(agent.registry.tasks(10).unwrap().is_empty());
}

#[tokio::test]
async fn local_storage_failure_is_not_a_core_communication_error() {
    let root = tempfile::tempdir().unwrap();
    let agent = AgentService::new(ManagerConfig {
        state_dir: root.path().join("state"),
        config_dir: root.path().join("config"),
        bin_dir: root.path().join("bin"),
        ..Default::default()
    })
    .unwrap();
    let (client, actor) =
        crate::manager::InstanceSupervisor::with_test_actor(root.path().join("actor"), |_, _| {
            Ok(SupervisorResult::Done("{}".into()))
        })
        .await
        .unwrap();
    assert!(agent.native.set(client).is_ok());
    agent
        .registry
        .fail_reads_for_test(Some("injected registry failure"));
    let response = agent
        .handle(Request::new(
            "observe",
            RequestBody::Query(Query::NetworkCore {
                instance: "proxy".into(),
            }),
        ))
        .await;
    assert!(matches!(
        response.result,
        Err(ApiError {
            code: ErrorCode::Internal,
            ..
        })
    ));
    actor.abort();
}
