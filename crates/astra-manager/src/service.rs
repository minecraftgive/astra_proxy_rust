use anyhow::{Context, Result};
use astra_ipc::management::{config::ManagerConfig, v2::*, v3};
use std::{collections::HashMap, sync::Arc, time::Duration};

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

async fn read_magic(stream: &mut astra_platform::platform::LocalStream) -> Option<[u8; 4]> {
    use tokio::io::AsyncReadExt;
    let mut magic = [0u8; 4];
    match tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut magic)).await {
        Ok(Ok(_)) => Some(magic),
        _ => None,
    }
}

async fn reject_overflow_connection(stream: &mut astra_platform::platform::LocalStream) {
    let Some(magic) = read_magic(stream).await else {
        return;
    };
    if &magic == b"AMV2" {
        if let Ok(Ok(request)) = tokio::time::timeout(
            Duration::from_secs(5),
            astra_ipc::management::client::receive_after_magic::<_, Request>(stream),
        )
        .await
        {
            let response = Response::error(
                request.id,
                ErrorCode::Conflict,
                "Management service busy; retry shortly",
            );
            send_response(stream, &response).await;
        }
    } else if magic == v3::MAGIC {
        if let Ok(Ok(frame)) = tokio::time::timeout(
            Duration::from_secs(5),
            v3::read_frame_after_magic(stream),
        )
        .await
        {
            if frame.header.kind == v3::FrameKind::RpcRequest {
                if let Ok(request) = serde_json::from_slice::<Request>(&frame.payload) {
                    let response = Response::error(
                        request.id,
                        ErrorCode::Conflict,
                        "Management service busy; retry shortly",
                    );
                    if let Ok(bytes) = v3::encode_json_frame(
                        v3::FrameKind::RpcResponse,
                        0,
                        frame.header.stream_id,
                        &response,
                    ) {
                        use tokio::io::AsyncWriteExt;
                        let _ = tokio::time::timeout(Duration::from_secs(5), async {
                            stream.write_all(&bytes).await?;
                            stream.flush().await
                        })
                        .await;
                    }
                }
            }
        }
    }
}

async fn serve_amv2_after_magic(
    stream: &mut astra_platform::platform::LocalStream,
    agent: Arc<crate::agent::AgentService>,
    events_ref: Arc<tokio::sync::Semaphore>,
) {
    let request = match tokio::time::timeout(
        Duration::from_secs(5),
        astra_ipc::management::client::receive_after_magic::<_, Request>(stream),
    )
    .await
    {
        Ok(Ok(request)) => request,
        _ => return,
    };
    let request_id = request.id.clone();
    let _events_permit = if matches!(&request.body, RequestBody::Query(Query::Events { .. })) {
        match tokio::time::timeout(Duration::from_secs(2), events_ref.acquire_owned()).await {
            Ok(Ok(permit)) => Some(permit),
            _ => {
                let response = Response::error(
                    request_id,
                    ErrorCode::Conflict,
                    "Too many concurrent event stream subscribers",
                );
                send_response(stream, &response).await;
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
                    send_response(stream, &response).await;
                }
                _ = wait_peer_disconnect(stream) => {}
                _ = tokio::time::sleep(Duration::from_secs(90)) => {
                    let response = Response::error(
                        request_id,
                        ErrorCode::Internal,
                        "Management query timed out",
                    );
                    send_response(stream, &response).await;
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
            send_response(stream, &response).await;
        }
    }
}

async fn send_amv3_response(
    writer_tx: &tokio::sync::mpsc::Sender<Vec<u8>>,
    stream_id: u32,
    response: &Response,
) {
    if let Ok(bytes) = v3::encode_json_frame(v3::FrameKind::RpcResponse, 0, stream_id, response) {
        let _ = writer_tx.send(bytes).await;
    }
}

fn dispatch_amv3_frame(
    frame: v3::Frame,
    agent: &Arc<crate::agent::AgentService>,
    events_ref: &Arc<tokio::sync::Semaphore>,
    writer_tx: &tokio::sync::mpsc::Sender<Vec<u8>>,
    subscriptions: &mut HashMap<u32, tokio::task::JoinHandle<()>>,
    in_flight_queries: &mut tokio::task::JoinSet<()>,
) {
    let stream_id = frame.header.stream_id;
    match frame.header.kind {
        v3::FrameKind::Ping => {
            if let Ok(bytes) = v3::encode_frame(
                v3::FrameKind::Pong,
                v3::Codec::Bincode,
                0,
                stream_id,
                &frame.payload,
            ) {
                let tx = writer_tx.clone();
                in_flight_queries.spawn(async move {
                    let _ = tx.send(bytes).await;
                });
            }
        }
        v3::FrameKind::RpcRequest => {
            let request: Request = match serde_json::from_slice(&frame.payload) {
                Ok(req) => req,
                Err(_) => return,
            };
            let request_id = request.id.clone();
            let agent = agent.clone();
            let writer_tx = writer_tx.clone();
            match &request.body {
                RequestBody::Query(_) => {
                    let is_events =
                        matches!(&request.body, RequestBody::Query(Query::Events { .. }));
                    let events_ref = events_ref.clone();
                    in_flight_queries.spawn(async move {
                        let _events_permit = if is_events {
                            match tokio::time::timeout(
                                Duration::from_secs(2),
                                events_ref.acquire_owned(),
                            )
                            .await
                            {
                                Ok(Ok(permit)) => Some(permit),
                                _ => {
                                    let response = Response::error(
                                        request_id,
                                        ErrorCode::Conflict,
                                        "Too many concurrent event stream subscribers",
                                    );
                                    send_amv3_response(&writer_tx, stream_id, &response).await;
                                    return;
                                }
                            }
                        } else {
                            None
                        };
                        let response = match tokio::time::timeout(
                            Duration::from_secs(90),
                            agent.handle(request),
                        )
                        .await
                        {
                            Ok(response) => response,
                            Err(_) => Response::error(
                                request_id,
                                ErrorCode::Internal,
                                "Management query timed out",
                            ),
                        };
                        send_amv3_response(&writer_tx, stream_id, &response).await;
                    });
                }
                RequestBody::Execute { .. } | RequestBody::Local(_) => {
                    // Accepted Execute/Local operations survive client disconnect just like AMV2.
                    tokio::spawn(async move {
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
                        send_amv3_response(&writer_tx, stream_id, &response).await;
                    });
                }
            }
        }
        v3::FrameKind::Subscribe => {
            let sub_req = if frame.payload.is_empty() {
                v3::SubscribeRequest { cursor: 0 }
            } else {
                match v3::decode_bincode_payload::<v3::SubscribeRequest>(&frame.payload) {
                    Ok(req) => req,
                    Err(_) => return,
                }
            };
            if let Some(previous) = subscriptions.remove(&stream_id) {
                previous.abort();
            }
            let agent = agent.clone();
            let events_ref = events_ref.clone();
            let writer_tx = writer_tx.clone();
            let handle = tokio::spawn(async move {
                let Ok(Ok(_events_permit)) =
                    tokio::time::timeout(Duration::from_secs(2), events_ref.acquire_owned()).await
                else {
                    return;
                };
                let mut rx = agent.subscribe_events();
                let mut last_cursor = sub_req.cursor;
                let current = *rx.borrow_and_update();
                if current > last_cursor {
                    if let Ok(instances_json) = agent.instances_json().await {
                        let event = v3::PushEvent::InstancesUpdated {
                            cursor: current,
                            instances_json,
                        };
                        if let Ok(bytes) =
                            v3::encode_bincode_frame(v3::FrameKind::PushEvent, 0, stream_id, &event)
                        {
                            if writer_tx.send(bytes).await.is_err() {
                                return;
                            }
                            last_cursor = current;
                        }
                    }
                }
                while rx.changed().await.is_ok() {
                    let seq = *rx.borrow_and_update();
                    if seq <= last_cursor {
                        continue;
                    }
                    if let Ok(instances_json) = agent.instances_json().await {
                        let event = v3::PushEvent::InstancesUpdated {
                            cursor: seq,
                            instances_json,
                        };
                        if let Ok(bytes) =
                            v3::encode_bincode_frame(v3::FrameKind::PushEvent, 0, stream_id, &event)
                        {
                            if writer_tx.send(bytes).await.is_err() {
                                break;
                            }
                            last_cursor = seq;
                        }
                    }
                }
            });
            subscriptions.insert(stream_id, handle);
        }
        v3::FrameKind::Unsubscribe => {
            if let Some(handle) = subscriptions.remove(&stream_id) {
                handle.abort();
            }
        }
        v3::FrameKind::Pong | v3::FrameKind::RpcResponse | v3::FrameKind::PushEvent => {}
    }
}

async fn serve_amv3_session(
    mut stream: astra_platform::platform::LocalStream,
    agent: Arc<crate::agent::AgentService>,
    events_ref: Arc<tokio::sync::Semaphore>,
) {
    let first_frame = match tokio::time::timeout(
        Duration::from_secs(5),
        v3::read_frame_after_magic(&mut stream),
    )
    .await
    {
        Ok(Ok(frame)) => frame,
        _ => return,
    };

    let (mut reader, mut writer) = tokio::io::split(stream);
    let (writer_tx, mut writer_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(256);
    let writer_task = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        while let Some(bytes) = writer_rx.recv().await {
            if writer.write_all(&bytes).await.is_err() {
                break;
            }
            while let Ok(more) = writer_rx.try_recv() {
                if writer.write_all(&more).await.is_err() {
                    return;
                }
            }
            if writer.flush().await.is_err() {
                break;
            }
        }
    });

    let mut subscriptions: HashMap<u32, tokio::task::JoinHandle<()>> = HashMap::new();
    let mut in_flight_queries: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();

    dispatch_amv3_frame(
        first_frame,
        &agent,
        &events_ref,
        &writer_tx,
        &mut subscriptions,
        &mut in_flight_queries,
    );

    loop {
        while in_flight_queries.try_join_next().is_some() {}
        match v3::read_frame(&mut reader).await {
            Ok(Some(frame)) => {
                dispatch_amv3_frame(
                    frame,
                    &agent,
                    &events_ref,
                    &writer_tx,
                    &mut subscriptions,
                    &mut in_flight_queries,
                );
            }
            Ok(None) | Err(_) => break,
        }
    }

    for (_, handle) in subscriptions.drain() {
        handle.abort();
    }
    in_flight_queries.abort_all();
    drop(writer_tx);
    writer_task.abort();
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
                        reject_overflow_connection(&mut stream).await;
                        return;
                    }
                }
            }
            let Some(magic) = read_magic(&mut stream).await else {
                return;
            };
            if &magic == b"AMV2" {
                serve_amv2_after_magic(&mut stream, agent, events_ref).await;
            } else if magic == v3::MAGIC {
                serve_amv3_session(stream, agent, events_ref).await;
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
