use super::*;
use astra_management::updates::{UpdateInstance, UpdateIntent, UpdateRequest, UpdateStatus};

#[tokio::test]
async fn read_and_watch_update_status_do_not_enter_the_mutation_queue() {
    let id = UpdateRequest::new(UpdateIntent::Stage {
        package: PathBuf::new(),
    })
    .operation_id;
    let root = std::env::temp_dir().join(format!("astra-update-watch-{id}"));
    let manager = Manager::load(root.join("state"), root.join("bundle"))
        .await
        .unwrap();
    let hub = Hub::new(&manager).unwrap();
    // Keep the receiver alive but deliberately never service it, as during a long update.
    let (sender, mut queued) = mpsc::channel(1);
    let (stopped, _stop) = mpsc::channel(1);
    let supervisor = InstanceSupervisor {
        hub: hub.clone(),
        sender,
        stopped,
        diagnostics: Arc::new(Semaphore::new(1)),
        probes: Default::default(),
    };
    let mut updates = hub.updates.subscribe();
    let first = supervisor.update_status();
    assert_eq!(first.schema_version, 1);
    let initial = updates.borrow_and_update().clone();
    assert_eq!(initial.schema_version, 1);
    let mut changed = manager.cached_update_status();
    changed.staged_release_id = Some("observed-during-work".into());
    hub.publish_updates(changed);
    timeout(Duration::from_millis(500), async {
        loop {
            updates.changed().await.unwrap();
            let status = updates.borrow_and_update().clone();
            if status.staged_release_id.as_deref() == Some("observed-during-work") {
                break;
            }
        }
    })
    .await
    .unwrap();
    assert!(queued.try_recv().is_err());
    assert!(
        !manager.home.join("updates").exists(),
        "reads and watches must not open/recover release-store journals"
    );
    drop(supervisor);
    drop(hub);
    drop(manager);
    let mut last_err = None;
    for _ in 0..30 {
        match fs::remove_dir_all(&root) {
            Ok(()) => {
                last_err = None;
                break;
            }
            Err(err) => {
                last_err = Some(err);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
    if let Some(err) = last_err {
        panic!("failed to remove {}: {err}", root.display());
    }
}

#[test]
fn gate_requires_observed_identity_and_idle_host() {
    let mut status = UpdateStatus::default();
    status.capabilities.experimental_enabled = true;
    status.capabilities.ordinary_user = true;
    status.instances.insert(
        "legacy".into(),
        UpdateInstance {
            reachable: true,
            status: Some(serde_json::json!({"active":1})),
            error: None,
            ..Default::default()
        },
    );
    apply_instance_gate(&mut status);
    assert!(!status.capabilities.activation_allowed);
    status.instances.get_mut("legacy").unwrap().status =
        Some(serde_json::json!({"boot_id":"one","paused":true}));
    apply_instance_gate(&mut status);
    assert!(!status.capabilities.activation_allowed);
    status.instances.get_mut("legacy").unwrap().status =
        Some(serde_json::json!({"boot_id":"one","paused":false,"busy":false}));
    apply_instance_gate(&mut status);
    assert!(status.capabilities.activation_allowed);
}
