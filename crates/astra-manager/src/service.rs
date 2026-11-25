use anyhow::{Context, Result};
use astra_management::{
    config::{AgentConfig, ManagerConfig},
    v2::*,
};
use std::{path::PathBuf, sync::Arc, time::Duration};

pub async fn run() -> Result<()> {
    if let Some(
        mode @ ("--maintenance-run"
        | "--maintenance-retry"
        | "--maintenance-previous"
        | "--maintenance-privileged"),
    ) = std::env::args().nth(1).as_deref()
    {
        let args: Vec<_> = std::env::args_os().skip(2).collect();
        anyhow::ensure!(
            args.len() == 2,
            "Maintenance requires STATE_DIRECTORY OPERATION_ID"
        );
        let home = PathBuf::from(&args[0]);
        let id = args[1]
            .to_str()
            .context("Invalid maintenance ID")?
            .to_owned();
        return if mode == "--maintenance-privileged" {
            crate::maintenance_privilege::run(home, id).await
        } else {
            crate::maintenance::run(home, id, mode.trim_start_matches("--maintenance-")).await
        };
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--install-system")) {
        return crate::install::run_helper(std::env::args_os().skip(2).collect());
    }
    let mut args = std::env::args().skip(1);
    let mut shutdown = false;
    let mut status = false;
    let home = astra_platform::platform::home_dir()?;
    let mut config = ManagerConfig {
        state_dir: home.join(".astra/tui"),
        config_dir: home.join(".astra/config"),
        bin_dir: std::env::current_exe()?
            .parent()
            .context("executable directory")?
            .to_path_buf(),
        agent: AgentConfig {
            id: "local".into(),
            name: "Local host".into(),
        },
        ..ManagerConfig::default()
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => {
                let path = args.next().context("--config requires path")?;
                config = ManagerConfig::load(std::path::Path::new(&path))?;
            }
            "--state-dir" => {
                config.state_dir = args.next().context("--state-dir requires path")?.into()
            }
            "--config-dir" => {
                config.config_dir = args.next().context("--config-dir requires path")?.into()
            }
            "--bin-dir" => config.bin_dir = args.next().context("--bin-dir requires path")?.into(),
            "--agent-id" => config.agent.id = args.next().context("--agent-id requires value")?,
            "--manager" => {}
            "--shutdown" => shutdown = true,
            "--status" => status = true,
            "--lang" => {
                args.next().context("--lang requires value")?;
            }
            "--help" | "-h" => {
                println!(
                    "astra-manager --config manager.toml\nLocal management v2 service.\nastra-host is the local-agent compatibility executable."
                );
                return Ok(());
            }
            _ => anyhow::bail!("Unknown manager argument: {arg}"),
        }
    }
    if shutdown || status {
        let id = format!("cli-{}", uuid::Uuid::new_v4());
        let body = if shutdown {
            RequestBody::Execute {
                operation_id: id.clone(),
                command: Command::Shutdown,
            }
        } else {
            RequestBody::Query(Query::Agents)
        };
        let response = astra_management::ManagerClient::new(config.endpoint())
            .request_v2(Request::new(id, body))
            .await?;
        match response.result {
            Ok(value) => println!("{}", serde_json::to_string_pretty(&value)?),
            Err(error) => anyhow::bail!("{:?}: {}", error.code, error.message),
        };
        return Ok(());
    }
    run_config(config).await
}

pub async fn run_config(mut config: ManagerConfig) -> Result<()> {
    config.validate()?;
    crate::private_dir(&config.state_dir)?;
    crate::private_dir(&config.config_dir)?;
    config.state_dir = std::fs::canonicalize(&config.state_dir)?;
    config.config_dir = std::fs::canonicalize(&config.config_dir)?;
    config.bin_dir = std::fs::canonicalize(&config.bin_dir)?;
    anyhow::ensure!(
        !config.state_dir.starts_with(&config.config_dir)
            && !config.config_dir.starts_with(&config.state_dir),
        "Configuration and state directories must be separate, non-nested directories"
    );
    if let Some(runtime) = &config.runtime_dir {
        crate::private_dir(runtime)?;
    }
    if let Ok(id) = std::env::var("ASTRA_MAINTENANCE_OPERATION") {
        use astra_management::maintenance as m;
        let mut record =
            m::read(&config.state_dir)?.context("Missing maintenance launch record")?;
        let own = astra_platform::lifecycle::capture(std::process::id())?;
        anyhow::ensure!(
            record.operation_id == id
                && record.phase == m::Phase::Starting
                && record.target == config.bin_dir
                && record.new_process.as_ref().is_none_or(|p| p == &own),
            "Maintenance launch identity mismatch"
        );
        record.new_process = Some(own);
        m::write(&record)?;
    } else {
        anyhow::ensure!(
            !astra_management::maintenance::pending(&config.state_dir)?,
            "Unfinished maintenance: open the local interface and explicitly retry or restore the previous version"
        );
    }
    let endpoint = config.endpoint();
    if let Some(parent) = endpoint.parent() {
        crate::private_dir(parent)?;
    }
    let listener = astra_platform::platform::bind_listener(&endpoint)
        .context("Management endpoint exists; an existing service is never replaced")?;
    astra_platform::platform::set_private(&endpoint, 0o600)?;
    let ipc_connections = config.limits.ipc_connections;
    let agent = crate::agent::AgentService::new(config)?;
    let mut native = agent.start_native().await?;
    let local = serve_local(listener, agent.clone(), ipc_connections);
    let mut completed = false;
    let result = tokio::select! {
        result = &mut native => { completed = true; result.context("native actor task")? },
        result = local => result,
        error = agent.database_closed() => Err(error),
        result = agent.retain_network() => result,
    };
    let diagnostic_cleanup = agent.stop_network().await;
    if !completed {
        native.abort();
        let _ = native.await;
    }
    let _diagnostic_pause = diagnostic_cleanup?;
    if result.is_ok() {
        agent.shutdown_servers().await?;
    }
    result
}

async fn serve_local(
    listener: astra_platform::platform::LocalListener,
    agent: Arc<crate::agent::AgentService>,
    max_connections: usize,
) -> Result<()> {
    let capacity = Arc::new(tokio::sync::Semaphore::new(max_connections));
    loop {
        let (mut stream, _) = match listener.accept().await {
            Ok(value) => value,
            Err(error) if astra_platform::supervision::transient_io(&error) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        let agent = agent.clone();
        let Ok(permit) = capacity.clone().try_acquire_owned() else {
            continue;
        };
        tokio::spawn(async move {
            let _permit = permit;
            let request = match tokio::time::timeout(
                Duration::from_secs(5),
                astra_management::client::receive::<_, Request>(&mut stream),
            )
            .await
            {
                Ok(Ok(request)) => request,
                _ => return,
            };
            let response = agent.handle(request).await;
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                astra_management::client::send(&mut stream, &response),
            )
            .await;
        });
    }
}

#[cfg(test)]
#[path = "test/service_crash_test.rs"]
mod crash_tests;
#[cfg(test)]
#[path = "test/service_test.rs"]
mod tests;
