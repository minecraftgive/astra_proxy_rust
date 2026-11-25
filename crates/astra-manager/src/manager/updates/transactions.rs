//! Durable request identity for staged package updates.
use super::*;
use astra_ipc::management::updates::{
    UpdateIntent, UpdateOperation, UpdatePhase, UpdateRequest, UpdateStatus,
};
use astra_update::{ImportOptions, ReleaseStore};

fn operation_path(home: &Path, id: &str) -> Result<PathBuf> {
    anyhow::ensure!(
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "Invalid update operation ID"
    );
    Ok(home.join("updates/operations").join(format!("{id}.json")))
}

fn read_optional<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl Updates {
    pub(in crate::manager) fn load(home: &Path, bin: &Path) -> Result<Self> {
        let root = home.join("updates");
        let mut status = UpdateStatus {
            runtime_directory: bin.into(),
            ..Default::default()
        };
        status.next_launch =
            read_optional::<Option<astra_update::CurrentRelease>>(&root.join("current.json"))?
                .flatten();
        if let Some(pending) = read_optional::<serde_json::Value>(&root.join("pending.json"))? {
            status.staged_release_id = pending
                .get("release_id")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
        }
        let entries = match fs::read_dir(root.join("operations")) {
            Ok(entries) => Some(entries),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        if let Some(entries) = entries {
            for entry in entries {
                let entry = entry?;
                if entry.path().extension().is_none_or(|e| e != "json") {
                    continue;
                }
                let operation: UpdateOperation = serde_json::from_slice(&fs::read(entry.path())?)?;
                anyhow::ensure!(
                    operation_path(home, &operation.request.operation_id)? == entry.path(),
                    "Update journal identity mismatch"
                );
                // An unfinished operation must stay visible even if a later staged import exists.
                let replace = status.operation.as_ref().is_none_or(|old| {
                    (old.phase.terminal() && !operation.phase.terminal())
                        || (old.phase.terminal() == operation.phase.terminal()
                            && operation.updated_at_ms > old.updated_at_ms)
                });
                if replace {
                    status.operation = Some(operation);
                }
            }
        }
        if let Some(operation) = &mut status.operation {
            if !operation.phase.terminal() {
                operation.phase = UpdatePhase::Failed;
                operation.error =
                    Some("The manager restarted before package staging finished".into());
            }
        }
        Ok(Self {
            status,
            ..Default::default()
        })
    }
}

impl Manager {
    pub(in crate::manager) fn lookup_update_operation(
        home: &Path,
        mut status: UpdateStatus,
        id: &str,
    ) -> Result<UpdateStatus> {
        let path = operation_path(home, id)?;
        if status
            .operation
            .as_ref()
            .is_none_or(|operation| operation.request.operation_id != id)
        {
            let operation: UpdateOperation =
                read_optional(&path)?.context("Unknown update operation")?;
            anyhow::ensure!(
                operation.request.operation_id == id,
                "Update journal identity mismatch"
            );
            status.operation = Some(operation);
        }
        Ok(status)
    }

    pub(in crate::manager) fn cached_update_status(&self) -> UpdateStatus {
        let mut status = self.updates.status.clone();
        status.runtime_directory = self.bin.clone();
        status.capabilities.operation_running = self.updates.tracking;
        status
    }

    pub(in crate::manager) fn publish_update_status(&self) {
        if let Some(hub) = &self.publisher {
            hub.publish_updates(self.cached_update_status());
        }
    }

    fn persist_update_operation(&mut self) -> Result<()> {
        if let Some(operation) = &mut self.updates.status.operation {
            operation.updated_at_ms = astra_ipc::progress::now_ms();
            let path = operation_path(&self.home, &operation.request.operation_id)?;
            private_dir(path.parent().unwrap())?;
            let result = atomic_write(&path, &serde_json::to_vec_pretty(operation)?);
            self.publish_update_status();
            result?;
        }
        Ok(())
    }

    fn update_checkpoint(
        &mut self,
        phase: UpdatePhase,
        change: impl FnOnce(&mut UpdateOperation),
    ) -> Result<()> {
        if !self.updates.tracking {
            return Ok(());
        }
        if let Some(operation) = &mut self.updates.status.operation {
            operation.phase = phase;
            change(operation);
        }
        astra_ipc::progress::report(
            phase.label(),
            "Update operation recorded by the resident manager",
        );
        self.persist_update_operation()
    }

    fn operation_reply(&self) -> Result<UpdateStatus> {
        let status = self.publisher.as_ref().map_or_else(
            || self.cached_update_status(),
            |hub| hub.update_status_snapshot(),
        );
        Ok(status)
    }

    pub(in crate::manager) async fn update_transaction(
        &mut self,
        request: UpdateRequest,
    ) -> Result<UpdateStatus> {
        let path = operation_path(&self.home, &request.operation_id)?;
        if let Some(current) = self
            .updates
            .status
            .operation
            .as_ref()
            .filter(|op| op.request.operation_id == request.operation_id)
        {
            anyhow::ensure!(
                current.request == request,
                "Operation ID is already bound to another update target"
            );
            return self.operation_reply();
        }
        if let Some(previous) = read_optional::<UpdateOperation>(&path)? {
            anyhow::ensure!(
                previous.request == request,
                "Operation ID is already bound to another update target"
            );
            // Retrying an acknowledged/partially acknowledged request is an observation, not a replay.
            let mut status = self.cached_update_status();
            status.operation = Some(previous);
            return Ok(status);
        }
        anyhow::ensure!(
            self.updates
                .status
                .operation
                .as_ref()
                .is_none_or(|op| op.phase.terminal()),
            "Another update operation is already in progress"
        );
        self.updates.status.operation = Some(UpdateOperation {
            request,
            phase: UpdatePhase::Validating,
            target_directory: None,
            release_id: None,
            pending_record_saved: false,
            error: None,
            updated_at_ms: astra_ipc::progress::now_ms(),
        });
        self.updates.tracking = true;
        if let Err(error) = self.persist_update_operation() {
            return self.finish_update_attempt(Err(
                error.context("Update journal could not be created; no staging work started")
            ));
        }
        let result = self.execute_update_operation().await;
        self.finish_update_attempt(result)
    }

    fn finish_update_attempt(&mut self, result: Result<()>) -> Result<UpdateStatus> {
        if let Err(error) = result {
            if let Some(operation) = &mut self.updates.status.operation {
                operation.error = Some(format!("{error:#}"));
                operation.phase = UpdatePhase::Failed;
            }
        }
        self.updates.tracking = false;
        if let Err(error) = self.persist_update_operation() {
            if let Some(operation) = &mut self.updates.status.operation {
                operation.error = Some(format!(
                    "{}; journal write failed: {error:#}",
                    operation
                        .error
                        .as_deref()
                        .unwrap_or("Update result recorded in memory")
                ));
            }
            self.publish_update_status();
        }
        self.operation_reply()
    }

    async fn execute_update_operation(&mut self) -> Result<()> {
        let operation = self
            .updates
            .status
            .operation
            .clone()
            .context("Missing update operation")?;
        let UpdateIntent::Stage { package } = &operation.request.intent;
        let store = ReleaseStore::new(&self.home);
        let importer = store.clone();
        let package = package.clone();
        let installed = tokio::task::spawn_blocking(move || {
            importer.import(package, &ImportOptions::default())
        })
        .await??;
        self.updates.status.staged_release_id = Some(installed.manifest.release_id.clone());
        atomic_write(
            &store.root().join("pending.json"),
            &serde_json::to_vec_pretty(&serde_json::json!({
                "release_id": installed.manifest.release_id,
                "directory": installed.directory,
                "state": "staged"
            }))?,
        )?;
        self.update_checkpoint(UpdatePhase::Staged, |op| {
            op.release_id = Some(installed.manifest.release_id);
            op.target_directory = Some(installed.directory);
            op.pending_record_saved = true;
        })
    }
}

#[cfg(test)]
#[path = "../../test/manager_updates_transactions_test.rs"]
mod tests;
