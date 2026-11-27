//! Read-only core observations. Capability absence and protocol failure never collapse together.
use super::*;

type Failure = (CoreQueryStatus, String);
enum TargetFailure {
    Observation(Failure),
    Internal(anyhow::Error),
}
impl From<Failure> for TargetFailure {
    fn from(failure: Failure) -> Self {
        Self::Observation(failure)
    }
}
fn io_failure(error: std::io::Error) -> Failure {
    (
        if error.kind() == std::io::ErrorKind::InvalidData {
            CoreQueryStatus::ProtocolError
        } else {
            CoreQueryStatus::CommunicationError
        },
        error.to_string(),
    )
}

impl AgentService {
    async fn network_core_target(&self, instance: &str) -> Result<(PathBuf, u32), TargetFailure> {
        let instances = self.instances().await.map_err(|error| {
            if error
                .chain()
                .any(|cause| cause.is::<crate::error::AgentError>())
            {
                TargetFailure::Internal(error)
            } else {
                TargetFailure::Observation((
                    CoreQueryStatus::CommunicationError,
                    format!("Read target instance: {error:#}"),
                ))
            }
        })?;
        let row = instances
            .into_iter()
            .find(|row| row.name == instance || row.id == instance)
            .ok_or_else(|| {
                (
                    CoreQueryStatus::InvalidRequest,
                    "Target instance not found".into(),
                )
            })?;
        if row.kind != CoreKind::Core {
            return Err((
                CoreQueryStatus::Unsupported,
                "Network core observation requires a core instance".into(),
            )
                .into());
        }
        let pid = row.pid.ok_or_else(|| {
            (
                CoreQueryStatus::CoreError,
                "Target core instance is not running".into(),
            )
        })?;
        Ok((
            self.config.state_dir.join(format!("{}.sock", row.name)),
            pid,
        ))
    }

    pub(super) async fn network_core(&self, instance: String) -> Result<NetworkCoreReply> {
        let mut reply = NetworkCoreReply {
            schema_version: 1,
            instance: instance.clone(),
            sampled_at_ms: registry::now(),
            status: CoreQueryStatus::Ok,
            message: None,
            identity: None,
        };
        let result = async {
            let (endpoint, pid) = self.network_core_target(&instance).await?;
            let identity = astra_ipc::control::identity(&endpoint)
                .await
                .map_err(io_failure)?;
            if identity.process.pid != pid {
                return Err((
                    CoreQueryStatus::ProtocolError,
                    "Managed core process changed during identity observation; refresh instances"
                        .into(),
                )
                    .into());
            }
            Ok(identity)
        }
        .await;
        match result {
            Ok(identity) => {
                reply.identity = Some(NetworkCoreIdentity {
                    version: identity.version,
                    boot_id: identity.boot_id,
                    pid: identity.process.pid,
                    applied_digest: identity.applied.map(|applied| applied.digest.to_string()),
                });
            }
            Err(TargetFailure::Observation((status, message))) => {
                reply.status = status;
                reply.message = Some(message);
            }
            Err(TargetFailure::Internal(error)) => return Err(error),
        }
        Ok(reply)
    }
}

#[cfg(test)]
#[path = "../test/network_core_bridge_test.rs"]
mod tests;
