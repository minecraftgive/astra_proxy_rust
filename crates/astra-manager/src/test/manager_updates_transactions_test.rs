use super::*;
use sha2::{Digest, Sha256};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let id = UpdateRequest::new(UpdateIntent::Stage {
            package: PathBuf::new(),
        })
        .operation_id;
        let path = std::env::temp_dir().join(format!("astra-update-operation-{id}"));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    async fn manager(&self) -> Manager {
        Manager::load(self.0.join("state"), self.0.join("bundle"))
            .await
            .unwrap()
    }
    fn package(&self) -> PathBuf {
        let directory = self.0.join("package");
        fs::create_dir_all(&directory).unwrap();
        let mut files = Vec::new();
        let mut components = std::collections::BTreeMap::new();
        for name in ["astra-host", "astra-tui", "astra-proxy", "astra-rule"] {
            let file = astra_platform::platform::executable(name);
            fs::write(directory.join(&file), name.as_bytes()).unwrap();
            files.push(astra_update::ReleaseFile {
                path: file,
                size: name.len() as u64,
                sha256: format!("{:x}", Sha256::digest(name.as_bytes())),
            });
            components.insert(name.into(), "test".into());
        }
        let manifest = astra_update::ReleaseManifest {
            schema_version: 1,
            role: Default::default(),
            release_id: "test-release".into(),
            target: astra_update::TARGET.into(),
            components,
            files,
            profile: None,
            mode: None,
            cargo_profile: None,
        };
        fs::write(
            directory.join(astra_update::MANIFEST_FILE),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        directory
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn stage_is_idempotent_even_after_source_disappears_and_does_not_select_it() {
    let fixture = Fixture::new();
    let mut manager = fixture.manager().await;
    let package = fixture.package();
    let request = UpdateRequest::new(UpdateIntent::Stage {
        package: package.clone(),
    });
    let first = manager.update_transaction(request.clone()).await.unwrap();
    assert_eq!(first.operation.unwrap().phase, UpdatePhase::Staged);
    assert!(first.next_launch.is_none());
    fs::remove_dir_all(&package).unwrap();
    let repeated = manager.update_transaction(request.clone()).await.unwrap();
    assert_eq!(repeated.operation.unwrap().phase, UpdatePhase::Staged);
    assert!(!manager.home.join("updates/current.json").exists());
    let conflict = UpdateRequest {
        operation_id: request.operation_id,
        intent: UpdateIntent::Stage {
            package: PathBuf::from("another"),
        },
    };
    assert!(manager
        .update_transaction(conflict)
        .await
        .unwrap_err()
        .to_string()
        .contains("bound to another"));
}

#[tokio::test]
async fn status_is_read_only_and_restart_exposes_unfinished_operation() {
    let fixture = Fixture::new();
    let mut manager = fixture.manager().await;
    assert!(!manager.home.join("updates").exists());
    let _ = manager.cached_update_status();
    assert!(
        !manager.home.join("updates").exists(),
        "status must not create release-store locks or recover journals"
    );
    let request = UpdateRequest::new(UpdateIntent::Stage {
        package: fixture.0.join("package"),
    });
    manager.updates.status.operation = Some(UpdateOperation {
        request,
        phase: UpdatePhase::Validating,
        target_directory: None,
        release_id: None,
        pending_record_saved: false,
        error: None,
        updated_at_ms: 1,
    });
    manager.persist_update_operation().unwrap();
    let loaded = Updates::load(&manager.home, &manager.bin).unwrap();
    assert_eq!(loaded.status.operation.unwrap().phase, UpdatePhase::Failed);
    assert!(operation_path(&manager.home, "../wrong").is_err());
}

#[tokio::test]
async fn operation_can_be_queried_by_identity_after_another_window_completes_an_update() {
    let fixture = Fixture::new();
    let mut manager = fixture.manager().await;
    let package = fixture.package();
    let first = UpdateRequest::new(UpdateIntent::Stage {
        package: package.clone(),
    });
    manager.update_transaction(first.clone()).await.unwrap();
    let next = UpdateRequest::new(UpdateIntent::Stage { package });
    manager.update_transaction(next.clone()).await.unwrap();
    let queried = Manager::lookup_update_operation(
        &manager.home,
        manager.cached_update_status(),
        &first.operation_id,
    )
    .unwrap();
    assert_eq!(queried.operation.unwrap().request, first);
    assert_eq!(manager.updates.status.operation.unwrap().request, next);
}
