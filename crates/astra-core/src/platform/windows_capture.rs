//! Per-executable netfilter2 capture, with Astra routing each new flow.
use crate::inbound::{Flow, FlowPolicy};
use crate::{proxy::session::Binding, runtime::Current, App};
use anyhow::{ensure, Context, Result};
use astra_model::{Inbound, Network, Target};
use astra_platform::process_routing::windows::netfilter::{self, Datagram, Rule};
use std::{
    collections::{BTreeMap, HashMap},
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
    driver: netfilter::Capture,
    datagrams: mpsc::Receiver<Datagram>,
    listeners: Vec<(u32, TcpListener)>,
    paths: Vec<String>,
}
impl Capture {
    pub(crate) async fn open(bindings: &BTreeMap<String, Binding>) -> Result<Self> {
        let mut rules = Vec::with_capacity(bindings.len());
        let mut listeners = Vec::new();
        let mut paths = Vec::new();
        for (path, binding) in bindings {
            let executable = Path::new(path);
            let index = u32::try_from(paths.len())?;
            let tcp_port = if matches!(binding, Binding::Block) {
                None
            } else {
                let v4 = TcpListener::bind("127.0.0.1:0").await?;
                let port = v4.local_addr()?.port();
                let v6 = TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, port)).await?;
                listeners.extend([(index, v4), (index, v6)]);
                Some(port)
            };
            rules.push(Rule {
                path: executable.into(),
                binding: index,
                tcp_port,
            });
            paths.push(path.clone());
        }
        let (driver, datagrams) =
            netfilter::Capture::open(rules).context("start netfilter2 per-application capture")?;
        Ok(Self {
            driver,
            datagrams,
            listeners,
            paths,
        })
    }

    pub(crate) async fn serve(
        mut self,
        current: Current,
        sessions: &mut JoinSet<()>,
    ) -> io::Result<()> {
        let mut inputs = JoinSet::new();
        let (send, mut receive) = mpsc::channel(128);
        for (index, listener) in self.listeners.drain(..) {
            let send = send.clone();
            inputs.spawn(async move {
                loop {
                    let (socket, source) = listener.accept().await?;
                    if send.send((socket, source, index)).await.is_err() {
                        return Ok(());
                    }
                }
            });
        }
        if !self.paths.is_empty() {
            inputs.spawn(serve_udp(
                self.datagrams,
                self.paths.clone(),
                current.clone(),
            ));
        }
        // Keep the sender open, including in a block-only or empty configuration.
        let _sender = send;
        loop {
            tokio::select! {
                Some(done) = inputs.join_next() => return done?,
                Some(_) = sessions.join_next() => {},
                Some((stream, source, index)) = receive.recv() => {
                    let Ok(listener_addr) = stream.local_addr() else { continue };
                    let Some(ctx) = self.driver.take_tcp(index, source, listener_addr) else { continue };
                    if ctx.source_pid == 0 || astra_platform::process_routing::owner::own_process(ctx.source_pid) {
                        continue;
                    }
                    let app = current.load_full();
                    let path = &self.paths[index as usize];
                    let Some(binding) = app.config.process_bindings.get(path).cloned() else { continue };
                    let Ok(permit) = app.permits.clone().try_acquire_owned() else { continue };
                    sessions.spawn(async move {
                        let _permit = permit;
                        if let Err(error) = forward_tcp(stream, source, app, binding, ctx.destination).await {
                            tracing::debug!(%error, "netfilter2 TCP session ended");
                        }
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

async fn forward_tcp(
    mut stream: TcpStream,
    source: SocketAddr,
    app: Arc<App>,
    binding: Binding,
    destination: SocketAddr,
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
    let mut remote = session.connect_tcp(&app).await?;
    let signal = app.egress_signal.clone();
    let _routes = app.route_leases.clone();
    drop(app);
    tokio::select! { result=crate::proxy::relay::relay(&mut stream,&mut remote)=>{result?;}, _=signal.cancelled()=>{}}
    Ok(())
}

async fn serve_udp(
    mut datagrams: mpsc::Receiver<Datagram>,
    paths: Vec<String>,
    current: Current,
) -> io::Result<()> {
    let mut workers = JoinSet::new();
    let mut flows = HashMap::<(u64, usize, SocketAddr), mpsc::Sender<Vec<u8>>>::new();
    while let Some(packet) = datagrams.recv().await {
        while workers.try_join_next().is_some() {}
        // A single UDP socket can send to multiple peers via sendto.
        let key = (
            packet.endpoint,
            packet.reply.generation(),
            packet.destination,
        );
        if flows.get(&key).is_none_or(|sender| sender.is_closed()) {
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
            flows.insert(key, sender);
            let (reply, source, destination) = (packet.reply, packet.source, packet.destination);
            workers.spawn(async move {
                let _permit = permit;
                if let Err(error) = udp_flow(app, binding, source, destination, receiver, |bytes| {
                    reply.send(bytes)
                })
                .await
                {
                    tracing::debug!(%error,%destination,"netfilter2 UDP session ended");
                }
            });
        }
        let _ = flows[&key].try_send(packet.bytes);
        tokio::task::yield_now().await;
    }
    Err(io::Error::new(
        io::ErrorKind::BrokenPipe,
        "netfilter2 datagram channel closed",
    ))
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
                } else {
                    tracing::debug!(%from,%peer,"unexpected captured UDP reply peer");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../test/windows_capture_runtime_test.rs"]
mod tests;
