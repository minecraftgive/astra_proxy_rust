use anyhow::{Context, Result};
use astra_ipc::management::{config::ManagerConfig, v2::*};
use std::{sync::Arc, time::Duration};

pub async fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let first = args.next();
    if first.as_deref() == Some("--network-diagnostics-stream") {
        use std::io::{Read, Write};
        // Keep the command shape compatible with isolated diagnostic launchers.
        let _path = args.next().context("expected config path")?;
        let mut input = String::new();
        std::io::stdin()
            .take(512 * 1024 + 1)
            .read_to_string(&mut input)?;
        anyhow::ensure!(
            input.len() <= 512 * 1024,
            "Network diagnostic request exceeds limit"
        );
        let request: astra_model::nettool::DetailedRequest = serde_json::from_str(&input)?;
        anyhow::ensure!(
            request.config.is_empty(),
            "Detailed diagnostics do not initialize a profile"
        );
        astra_nettool::run_detailed_context(&request, |event| {
            let mut output = std::io::stdout().lock();
            serde_json::to_writer(&mut output, &event)?;
            writeln!(output)?;
            output.flush()?;
            Ok(())
        })
        .await?;
        return Ok(());
    }
    let mut args = first.into_iter().chain(args);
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
                    "astra-tui --manager [--config manager.toml] [--state-dir DIR] [--config-dir DIR] [--bin-dir DIR] [--status] [--shutdown]\nLocal management v{VERSION} service."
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
            RequestBody::Query(Query::Hello)
        };
        let response = astra_ipc::management::ManagerClient::new(config.endpoint())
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
        result = agent.retain_network() => result,
    };
    let diagnostic_cleanup = agent.stop_network().await;
    if !completed {
        native.abort();
        let _ = native.await;
    }
    let _diagnostic_pause = diagnostic_cleanup?;
    result
}

async fn wait_peer_disconnect(stream: &mut astra_platform::platform::LocalStream) {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 16];
    let mut trailing = 0usize;
    loop {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                trailing += n;
                if trailing > 64 {
                    return;
                }
            }
        }
    }
}

async fn send_response(
    stream: &mut astra_platform::platform::LocalStream,
    response: &Response,
) {
    let _ = tokio::time::timeout(
        Duration::from_secs(35),
        astra_ipc::management::client::send(stream, response),
    )
    .await;
}

async fn serve_local(
    listener: astra_platform::platform::LocalListener,
    agent: Arc<crate::agent::AgentService>,
    max_connections: usize,
) -> Result<()> {
    let capacity = Arc::new(tokio::sync::Semaphore::new(max_connections.max(4)));
    let events_capacity = Arc::new(tokio::sync::Semaphore::new((max_connections / 2).clamp(2, 16)));
    let overflow = Arc::new(tokio::sync::Semaphore::new(16));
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
        let (capacity_permit, overflow_permit) = match capacity.clone().try_acquire_owned() {
            Ok(permit) => (Some(permit), None),
            Err(_) => match overflow.clone().try_acquire_owned() {
                Ok(permit) => (None, Some(permit)),
                Err(_) => continue,
            },
        };
        let capacity_ref = capacity.clone();
        let events_ref = events_capacity.clone();
        tokio::spawn(async move {
            let mut _capacity_permit = capacity_permit;
            let overflow_permit = overflow_permit;
            if _capacity_permit.is_none() {
                match tokio::time::timeout(Duration::from_secs(2), capacity_ref.acquire_owned())
                    .await
                {
                    Ok(Ok(promoted)) => {
                        drop(overflow_permit);
                        _capacity_permit = Some(promoted);
                    }
                    _ => {
                        if let Ok(Ok(request)) = tokio::time::timeout(
                            Duration::from_secs(5),
                            astra_ipc::management::client::receive::<_, Request>(&mut stream),
                        )
                        .await
                        {
                            let response = Response::error(
                                request.id,
                                ErrorCode::Conflict,
                                "Management service busy; retry shortly",
                            );
                            send_response(&mut stream, &response).await;
                        }
                        return;
                    }
                }
            }
            let request = match tokio::time::timeout(
                Duration::from_secs(5),
                astra_ipc::management::client::receive::<_, Request>(&mut stream),
            )
            .await
            {
                Ok(Ok(request)) => request,
                _ => return,
            };
            let request_id = request.id.clone();
            let _events_permit = if matches!(&request.body, RequestBody::Query(Query::Events { .. }))
            {
                match tokio::time::timeout(Duration::from_secs(2), events_ref.acquire_owned()).await
                {
                    Ok(Ok(permit)) => Some(permit),
                    _ => {
                        let response = Response::error(
                            request_id,
                            ErrorCode::Conflict,
                            "Too many concurrent event stream subscribers",
                        );
                        send_response(&mut stream, &response).await;
                        return;
                    }
                }
            } else {
                None
            };
            match &request.body {
                RequestBody::Query(_) => {
                    let handle = agent.handle(request);
                    tokio::pin!(handle);
                    tokio::select! {
                        response = &mut handle => {
                            send_response(&mut stream, &response).await;
                        }
                        _ = wait_peer_disconnect(&mut stream) => {
                            return;
                        }
                        _ = tokio::time::sleep(Duration::from_secs(90)) => {
                            let response = Response::error(
                                request_id,
                                ErrorCode::Internal,
                                "Management query timed out",
                            );
                            send_response(&mut stream, &response).await;
                        }
                    }
                }
                RequestBody::Execute { .. } | RequestBody::Local(_) => {
                    let response = match tokio::time::timeout(
                        Duration::from_secs(300),
                        agent.handle(request),
                    )
                    .await
                    {
                        Ok(response) => response,
                        Err(_) => Response::error(
                            request_id,
                            ErrorCode::OutcomeUnknown,
                            "Management operation timed out; query operation ID before retrying",
                        ),
                    };
                    send_response(&mut stream, &response).await;
                }
            }
        });
    }
}

#[cfg(test)]
#[path = "test/service_crash_test.rs"]
mod crash_tests;
#[cfg(test)]
#[path = "test/service_test.rs"]
mod tests;
