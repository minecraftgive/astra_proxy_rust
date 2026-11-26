use super::*;
use std::time::Duration;
use tokio::{sync::oneshot, time::timeout};

fn test_agent(root: &Path) -> Arc<AgentService> {
    AgentService::new(ManagerConfig {
        state_dir: root.join("state"),
        config_dir: root.join("config"),
        bin_dir: root.join("bin"),
        ..Default::default()
    })
    .unwrap()
}

fn diagnostic() -> Command {
    Command::NetworkDiagnostics {
        instance: "proxy".into(),
        request: NetworkDiagnosticsRequest {
            egress: astra_model::nettool::Egress::System,
            probe: astra_model::nettool::Probe::Tcp {
                host: "127.0.0.1".into(),
                port: 9,
            },
            count: 1,
            interval_ms: "0".into(),
            timeout_ms: "100".into(),
            resolver: None,
            family: None,
        },
    }
}

fn execute(id: &str, command: Command) -> Request {
    Request::new(
        format!("request-{id}"),
        RequestBody::Execute {
            operation_id: id.into(),
            command,
        },
    )
}

async fn finished_report(agent: &AgentService, id: &str) -> NetworkReport {
    timeout(Duration::from_secs(3), async {
        loop {
            let report = agent.registry.network_report(id, None).unwrap();
            if report.state.terminal() {
                return report;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn diagnostics_bypass_mutation_lock_while_configuration_commands_remain_serialized() {
    let root = tempfile::tempdir().unwrap();
    let agent = test_agent(root.path());
    let serial = agent.mutation.lock().await;
    let mutation = agent.handle(execute(
        "config-change",
        Command::Start {
            instance: "proxy".into(),
        },
    ));
    tokio::pin!(mutation);
    assert!(timeout(Duration::from_millis(30), &mut mutation)
        .await
        .is_err());
    // Persisting a mutating operation also remains behind its original lock.
    assert!(agent.registry.task("config-change").is_err());
    let response = timeout(
        Duration::from_secs(2),
        agent.handle(execute("diagnostic", diagnostic())),
    )
    .await
    .unwrap();
    assert!(matches!(
        response.result,
        Ok(ResponseBody::Task(Task {
            state: TaskState::Running,
            ..
        }))
    ));
    assert!(agent.registry.task("diagnostic").is_ok());
    drop(serial);
    // This fixture has no native actor; failure must occur only after dispatch.
    assert!(timeout(Duration::from_secs(2), &mut mutation)
        .await
        .unwrap()
        .result
        .is_err());
    assert!(matches!(
        agent.registry.task("config-change").unwrap().state,
        TaskState::Failed
    ));
    assert_eq!(
        finished_report(&agent, "diagnostic").await.state,
        NetworkState::Failed
    );
}

#[tokio::test]
async fn duplicate_diagnostic_returns_original_task_and_input_changes_conflict() {
    let root = tempfile::tempdir().unwrap();
    let agent = test_agent(root.path());
    assert!(agent
        .handle(execute("once", diagnostic()))
        .await
        .result
        .is_ok());
    let original = finished_report(&agent, "once").await;
    let task = agent.registry.task("once").unwrap();
    let retry = agent
        .handle(execute("once", diagnostic()))
        .await
        .result
        .unwrap();
    let ResponseBody::Task(retry) = retry else {
        panic!("Expected original task")
    };
    assert_eq!(
        serde_json::to_value(retry).unwrap(),
        serde_json::to_value(task).unwrap()
    );
    let after = agent.registry.network_report("once", None).unwrap();
    assert_eq!(
        serde_json::to_value(original).unwrap(),
        serde_json::to_value(after).unwrap()
    );
    let mut changed = diagnostic();
    if let Command::NetworkDiagnostics { request, .. } = &mut changed {
        request.count = 2;
    }
    assert!(matches!(
        agent.handle(execute("once", changed)).await.result,
        Err(ApiError {
            code: ErrorCode::Conflict,
            ..
        })
    ));
}

#[tokio::test]
async fn cancel_task_waits_for_cleanup_and_durable_terminal_report_outside_mutation_lock() {
    let root = tempfile::tempdir().unwrap();
    let agent = test_agent(root.path());
    let (started, running) = oneshot::channel();
    let (observed, cancellation_observed) = oneshot::channel();
    let (cleanup, release_cleanup) = oneshot::channel();
    agent
        .diagnostics
        .submit(
            "running".into(),
            "fixture".into(),
            move |output, mut cancel| async move {
                output
                    .send(astra_model::nettool::Event::Attempt(
                        astra_model::nettool::Attempt {
                            seq: 1,
                            rtt_ms: Some(1.0),
                            detail: "evidence-must-not-be-copied-into-cancel-operation".into(),
                            error: None,
                        },
                    ))
                    .await
                    .unwrap();
                started.send(()).unwrap();
                crate::network::cancelled(&mut cancel).await;
                observed.send(()).unwrap();
                release_cleanup.await.unwrap();
                Ok(())
            },
        )
        .await
        .unwrap();
    running.await.unwrap();
    let serial = agent.mutation.lock().await;
    let cancel_agent = agent.clone();
    let mut cancellation = tokio::spawn(async move {
        cancel_agent
            .handle(execute(
                "cancel",
                Command::CancelTask {
                    operation_id: "running".into(),
                },
            ))
            .await
    });
    timeout(Duration::from_secs(2), cancellation_observed)
        .await
        .unwrap()
        .unwrap();
    assert!(timeout(Duration::from_millis(30), &mut cancellation)
        .await
        .is_err());
    assert!(!agent
        .registry
        .network_report("running", None)
        .unwrap()
        .state
        .terminal());
    cleanup.send(()).unwrap();
    let response = timeout(Duration::from_secs(2), cancellation)
        .await
        .unwrap()
        .unwrap();
    let Ok(ResponseBody::NetworkReport(report)) = response.result else {
        panic!("Expected terminal report")
    };
    assert_eq!(report.state, NetworkState::Cancelled);
    assert!(report.finished_ms.is_some());
    assert!(report
        .items
        .iter()
        .any(|item| item.data["detail"] == "evidence-must-not-be-copied-into-cancel-operation"));
    let receipt = agent.registry.operation_response("cancel").unwrap();
    let receipt_json = serde_json::to_string(&receipt).unwrap();
    assert!(!receipt_json.contains("evidence-must-not-be-copied-into-cancel-operation"));
    assert!(matches!(
        receipt,
        ResponseBody::Cancellation(Cancellation::AlreadyFinished(_))
    ));
    assert!(
        receipt_json.len() < 2048,
        "cancellation receipts must stay compact"
    );
    assert!(matches!(
        agent.registry.task("running").unwrap().state,
        TaskState::Failed
    ));
    drop(serial);
}

#[tokio::test]
async fn terminal_storage_failure_is_queryable_and_blocks_new_admission() {
    let root = tempfile::tempdir().unwrap();
    let agent = test_agent(root.path());
    agent.registry.fail_network_state_for_test(
        Some(("storage-failure", NetworkState::Complete)),
        "fixture terminal storage failure",
    );

    let fingerprint = registry::revision(&serde_json::to_string(&diagnostic()).unwrap());
    agent
        .diagnostics
        .submit(
            "storage-failure".into(),
            fingerprint,
            |output, _| async move {
                output
                    .send(astra_model::nettool::Event::Attempt(
                        astra_model::nettool::Attempt {
                            seq: 1,
                            rtt_ms: Some(1.0),
                            detail: "local fixture evidence".into(),
                            error: None,
                        },
                    ))
                    .await?;
                Ok(())
            },
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while agent
            .diagnostics
            .outcome_failure("storage-failure")
            .is_none()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    for response in [
        agent
            .handle(Request::new(
                "query-task",
                RequestBody::Query(Query::Task {
                    operation_id: "storage-failure".into(),
                }),
            ))
            .await,
        agent
            .handle(Request::new(
                "query-report",
                RequestBody::Query(Query::NetworkReport {
                    operation_id: "storage-failure".into(),
                    cursor: None,
                }),
            ))
            .await,
        agent.handle(execute("storage-failure", diagnostic())).await,
    ] {
        let Err(ApiError { code, message, .. }) = response.result else {
            panic!("Expected an explicit unknown outcome, not a stale running task");
        };
        assert!(matches!(code, ErrorCode::OutcomeUnknown));
        assert!(message.contains("fixture terminal storage failure"));
    }

    let response = agent
        .handle(Request::new(
            "query-tasks",
            RequestBody::Query(Query::Tasks { limit: Some(10) }),
        ))
        .await;
    let Ok(ResponseBody::Tasks(tasks)) = response.result else {
        panic!("Expected compatible task list");
    };
    let task = tasks
        .iter()
        .find(|task| task.id == "storage-failure")
        .unwrap();
    assert!(matches!(task.state, TaskState::OutcomeUnknown));
    assert!(task.message.contains("fixture terminal storage failure"));

    let rejected = agent.handle(execute("new-job", diagnostic())).await;
    assert!(matches!(
        rejected.result,
        Err(ApiError {
            code: ErrorCode::Conflict,
            ..
        })
    ));
    assert!(agent.registry.task("new-job").is_err());
}
