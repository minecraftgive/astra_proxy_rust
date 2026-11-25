//! Native WFP session. Only paths selected by this instance receive listeners.
use crate::inbound::{Flow, FlowPolicy};
use crate::{proxy::session::Binding, runtime::Current, App};
use anyhow::{ensure, Context, Result};
use astra_model::{Inbound, Network, Target};
use astra_platform::process_routing::windows::{
    udp, AppClaim, BlockLease, RedirectContext, TcpRedirector,
};
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io,
    net::SocketAddr,
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinSet,
};

pub(crate) struct Capture {
    // Release filters before releasing path claims.
    _redirect: Option<TcpRedirector>,
    _udp: Option<udp::UdpCapture>,
    _blocks: Vec<BlockLease>,
    listeners: Vec<(String, TcpListener)>,
    channel: Option<(File, Arc<std::os::windows::io::OwnedHandle>)>,
    paths: Vec<String>,
    _claims: Vec<AppClaim>,
}
impl Capture {
    pub(crate) async fn open(bindings: &BTreeMap<String, Binding>) -> Result<Self> {
        let mut capture = Self {
            _redirect: None,
            _udp: None,
            _blocks: vec![],
            listeners: vec![],
            channel: None,
            paths: vec![],
            _claims: vec![],
        };
        for (path, binding) in bindings {
            let executable = Path::new(path);
            capture
                ._claims
                .push(AppClaim::acquire(executable).with_context(|| {
                    format!(
                    "claim application {path} (check elevation and ownership by another instance)"
                )
                })?);
            if matches!(binding, Binding::Block) {
                capture._blocks.push(BlockLease::acquire(executable)?);
                continue;
            }
            let v4 = TcpListener::bind("127.0.0.1:0").await?;
            let port = v4.local_addr()?.port();
            let v6 = TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, port)).await?;
            if capture._redirect.is_none() {
                capture._redirect = Some(TcpRedirector::open()?);
            }
            capture._redirect.as_mut().unwrap().set(
                executable,
                std::process::id().try_into()?,
                port.try_into()?,
            )?;
            capture.paths.push(path.clone());
            capture
                .listeners
                .extend([(path.clone(), v4), (path.clone(), v6)]);
        }
        if !capture.paths.is_empty() {
            let selected = capture
                .paths
                .iter()
                .enumerate()
                .map(|(i, p)| (Path::new(p), i as u32))
                .collect::<Vec<_>>();
            let channel =
                udp::UdpCapture::open(&selected).context("install AstraRoute UDP capture")?;
            capture.channel = Some(channel.channel()?);
            capture._udp = Some(channel);
        }
        Ok(capture)
    }

    pub(crate) async fn serve(
        mut self,
        current: Current,
        sessions: &mut JoinSet<()>,
    ) -> io::Result<()> {
        let mut inputs = JoinSet::new();
        let (send, mut receive) = mpsc::channel(128);
        for (path, listener) in self.listeners.drain(..) {
            let send = send.clone();
            inputs.spawn(async move {
                loop {
                    let (socket, source) = listener.accept().await?;
                    if send.send((socket, source, path.clone())).await.is_err() {
                        return Ok(());
                    }
                }
            });
        }
        if let Some(channel) = self.channel.take() {
            let current = current.clone();
            let paths = std::mem::take(&mut self.paths);
            inputs.spawn(serve_udp(channel, paths, current));
        }
        // Keep the sender open, including in a block-only or empty configuration.
        let _sender = send;
        loop {
            tokio::select! {
                Some(done)=inputs.join_next()=>return done?,
                Some(_)=sessions.join_next()=>{},
                Some((stream,source,path))=receive.recv()=>{
                    let app=current.load_full();
                    let Some(binding)=app.config.process_bindings.get(&path).cloned() else {continue};
                    let Ok(permit)=app.permits.clone().try_acquire_owned() else {continue};
                    sessions.spawn(async move {
                        let _permit=permit;
                        if let Err(error)=tcp(stream,source,app,binding).await {tracing::debug!(%error,"WFP TCP session ended");}
                    });
                }
            }
        }
    }
}

fn scoped_binding(destination: SocketAddr, binding: Binding) -> Result<Binding> {
    if let SocketAddr::V6(v6) = destination {
        if v6.scope_id() != 0 {
            match binding {
                Binding::Direct => {
                    return Ok(Binding::Interface {
                        name: v6.scope_id().to_string(),
                    })
                }
                Binding::Interface { ref name } => ensure!(
                    crate::platform::windows_network::interface_index(name)? == v6.scope_id(),
                    "conflicting IPv6 destination scope"
                ),
                _ => anyhow::bail!("a scoped IPv6 destination requires its local interface"),
            }
        }
    }
    Ok(binding)
}

async fn tcp(stream: TcpStream, source: SocketAddr, app: Arc<App>, binding: Binding) -> Result<()> {
    let ctx = RedirectContext::read(&stream)?;
    ensure!(
        ctx.source_pid != 0 && !astra_platform::process_routing::owner::own_process(ctx.source_pid),
        "invalid WFP source PID"
    );
    forward_tcp(
        stream,
        source,
        app,
        binding,
        ctx.destination,
        move |socket| ctx.apply_to_outgoing(socket),
    )
    .await
}

async fn forward_tcp(
    mut stream: TcpStream,
    source: SocketAddr,
    app: Arc<App>,
    binding: Binding,
    destination: SocketAddr,
    setup: impl Fn(&tokio::net::TcpSocket) -> io::Result<()> + Send + Sync + 'static,
) -> Result<()> {
    let target = Target {
        host: destination.ip().to_string(),
        port: destination.port(),
    };
    let session = Flow::new(
        &target,
        Inbound::ProcessCapture,
        Network::Tcp,
        Some(source),
        Some(destination),
    )
    .plan(
        &app,
        FlowPolicy::Bound(scoped_binding(destination, binding)?),
    )
    .await?;
    let mut remote = meow_common::WINDOWS_TCP_SETUP
        .scope(Box::new(setup), session.connect_tcp(&app))
        .await?;
    let signal = app.egress_signal.clone();
    let _routes = app.route_leases.clone();
    drop(app);
    tokio::select! { result=crate::proxy::relay::relay(&mut stream,&mut remote)=>{result?;}, _=signal.cancelled()=>{}}
    Ok(())
}

async fn serve_udp(
    (channel, ready): (File, Arc<std::os::windows::io::OwnedHandle>),
    paths: Vec<String>,
    current: Current,
) -> io::Result<()> {
    let channel = Arc::new(channel);
    let mut buffer = vec![0; udp::RECEIVE_SIZE];
    let mut workers = JoinSet::new();
    let mut flows = HashMap::<u64, mpsc::Sender<Vec<u8>>>::new();
    loop {
        while workers.try_join_next().is_some() {}
        let Some(packet) = udp::read_datagram(&channel, &mut buffer)? else {
            udp::wait_readable(ready.clone()).await?;
            continue;
        };
        if flows
            .get(&packet.flow)
            .is_none_or(|sender| sender.is_closed())
        {
            flows.retain(|_, sender| !sender.is_closed());
            let app = current.load_full();
            let Ok(permit) = app.udp_permits.clone().try_acquire_owned() else {
                continue;
            };
            let Some(binding) = paths
                .get(packet.binding as usize)
                .and_then(|p| app.config.process_bindings.get(p))
                .cloned()
            else {
                continue;
            };
            let (sender, receiver) = mpsc::channel(8);
            flows.insert(packet.flow, sender);
            let (flow, source, destination) = (packet.flow, packet.source, packet.destination);
            let channel = channel.clone();
            workers.spawn(async move {
                let _permit = permit;
                if let Err(error) = udp_flow(app, binding, source, destination, receiver, |bytes| {
                    udp::reply_datagram(&channel, flow, bytes)
                })
                .await
                {
                    tracing::debug!(%error,%destination,"WFP UDP session ended");
                }
            });
        }
        let _ = flows[&packet.flow].try_send(packet.bytes.to_vec());
        tokio::task::yield_now().await;
    }
}
async fn udp_flow(
    app: Arc<App>,
    binding: Binding,
    source: SocketAddr,
    destination: SocketAddr,
    mut input: mpsc::Receiver<Vec<u8>>,
    reply_to_app: impl Fn(&[u8]) -> io::Result<()>,
) -> Result<()> {
    let target = Target {
        host: destination.ip().to_string(),
        port: destination.port(),
    };
    let session = Flow::new(
        &target,
        Inbound::ProcessCapture,
        Network::Udp,
        Some(source),
        Some(destination),
    )
    .plan(
        &app,
        FlowPolicy::Bound(scoped_binding(destination, binding)?),
    )
    .await?;
    let limit = Duration::from_secs(app.config.connect_timeout_secs);
    let peer = if session.target == target {
        destination
    } else {
        tokio::time::timeout(
            limit,
            app.lookup_real(&session.target.host, session.target.port),
        )
        .await??
        .into_iter()
        .next()
        .context("no real address for captured UDP destination")?
    };
    let remote = tokio::time::timeout(limit, session.open_udp(&app)).await??;
    let idle = Duration::from_secs(app.config.udp_idle_timeout_secs);
    let signal = app.egress_signal.clone();
    let _routes = app.route_leases.clone();
    drop(app);
    let mut reply = vec![0; 65535];
    loop {
        tokio::select! {
            _ = signal.cancelled() => break,
            _ = tokio::time::sleep(idle) => break,
            payload = input.recv() => match payload {
                Some(bytes) => remote.send(&bytes, peer).await?,
                None => break,
            },
            received = remote.recv(&mut reply) => {
                let (n, from) = received?;
                if from == peer || from.ip().is_unspecified() {
                    reply_to_app(&reply[..n])?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../test/windows_capture_runtime_test.rs"]
mod tests;
