use super::*;

fn group_app(socks: SocketAddr) -> App {
    let nodes = crate::chain_tests::node("node", socks, None);
    let config =
        format!("socks5_listen='127.0.0.1:1081'\n{nodes}\n[proxy_groups.work]\nmembers=['node']");
    App::from_texts(
        Path::new("wfp-test.toml"),
        config,
        Some("default_action='block'\n".into()),
    )
    .unwrap()
}

#[tokio::test]
async fn captured_tcp_sets_up_the_physical_socket_before_dialing_each_exit() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use windows_sys::Win32::NetworkManagement::IpHelper::GetBestInterface;

    tokio::time::timeout(Duration::from_secs(15), async {
        let socks = crate::chain_tests::socks_server().await;
        let app = Arc::new(group_app(socks.addr));
        let mut loopback = 0;
        let status = unsafe { GetBestInterface(u32::from_ne_bytes([127, 0, 0, 1]), &mut loopback) };
        ensure!(status == 0, "loopback interface lookup failed: {status}");
        for ip in ["127.0.0.1", "::1"] {
            let listener = TcpListener::bind((ip, 0)).await?;
            let origin = TcpListener::bind((ip, 0)).await?;
            let original = origin.local_addr()?;
            for binding in [
                Binding::Direct,
                Binding::Interface {
                    name: loopback.to_string(),
                },
                Binding::Proxy { tag: "node".into() },
                Binding::Proxy { tag: "work".into() },
            ] {
                let route = format!("{binding:?} to {original}");
                let proxied = matches!(binding, Binding::Proxy { .. });
                let before = socks.targets.lock().unwrap().len();
                let (mut client, (stream, source)) = tokio::try_join!(
                    TcpStream::connect(listener.local_addr()?),
                    listener.accept()
                )?;
                let calls = Arc::new(AtomicUsize::new(0));
                let count = calls.clone();
                let forward = forward_tcp(
                    stream,
                    source,
                    app.clone(),
                    binding,
                    original,
                    move |socket| {
                        assert!(socket2::SockRef::from(socket).peer_addr().is_err());
                        count.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    },
                );
                let request = async {
                    client.write_all(b"request").await?;
                    client.shutdown().await?;
                    let mut reply = Vec::new();
                    client.read_to_end(&mut reply).await?;
                    ensure!(reply == b"reply");
                    Ok::<_, anyhow::Error>(())
                };
                let response = async {
                    let (mut stream, _) = origin.accept().await?;
                    let mut body = Vec::new();
                    stream.read_to_end(&mut body).await?;
                    ensure!(body == b"request");
                    stream.write_all(b"reply").await?;
                    stream.shutdown().await?;
                    Ok::<_, anyhow::Error>(())
                };
                tokio::try_join!(forward, request, response).with_context(|| route.clone())?;
                assert_eq!(calls.load(Ordering::SeqCst), 1, "{route}");
                let targets = socks.targets.lock().unwrap();
                assert_eq!(targets.len() - before, usize::from(proxied));
                if proxied {
                    let last = targets.last().unwrap();
                    assert_eq!(last.host.parse::<std::net::IpAddr>()?, original.ip());
                    assert_eq!(last.port, original.port());
                }
            }
        }
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn captured_tcp_stops_before_connect_when_redirect_records_are_unavailable() -> Result<()> {
    let peer = TcpListener::bind("127.0.0.1:0").await?;
    let original = peer.local_addr()?;
    let app = Arc::new(group_app(original));
    let ingress = TcpListener::bind("127.0.0.1:0").await?;
    for binding in [Binding::Direct, Binding::Proxy { tag: "work".into() }] {
        let (_client, (stream, source)) =
            tokio::try_join!(TcpStream::connect(ingress.local_addr()?), ingress.accept())?;
        let error = forward_tcp(stream, source, app.clone(), binding, original, |_| {
            Err(io::Error::other("test redirect record unavailable"))
        });
        let error = tokio::time::timeout(Duration::from_secs(2), error)
            .await?
            .unwrap_err();
        ensure!(
            format!("{error:#}").contains("test redirect record unavailable"),
            "{error:#}"
        );
    }
    // Both the direct destination and the configured SOCKS server are this
    // listener. A successful physical connect would already be in its backlog.
    ensure!(
        tokio::time::timeout(Duration::from_millis(100), peer.accept())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn captured_udp_uses_group_and_delivers_empty_and_binary_replies() {
    let exchange = async {
        let server = crate::chain_tests::socks_server().await;
        let app = group_app(server.addr);
        let echo = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let destination = echo.local_addr().unwrap();
        let (send, input) = mpsc::channel(2);
        let (reply, mut received) = mpsc::unbounded_channel();
        let worker = tokio::spawn(udp_flow(
            Arc::new(app),
            Binding::Proxy { tag: "work".into() },
            "127.0.0.1:18999".parse().unwrap(),
            destination,
            input,
            move |bytes| reply.send(bytes.to_vec()).map_err(io::Error::other),
        ));
        for body in [vec![], vec![0x83; 1200]] {
            send.send(body.clone()).await.unwrap();
            let mut buffer = [0; 1500];
            let (size, from) = echo.recv_from(&mut buffer).await.unwrap();
            assert_eq!(&buffer[..size], &body);
            echo.send_to(&body, from).await.unwrap();
            assert_eq!(received.recv().await.unwrap(), body);
        }
        assert!(!server.targets.lock().unwrap().is_empty());
        drop(send);
        worker.await.unwrap().unwrap();
    };
    tokio::time::timeout(Duration::from_secs(5), exchange)
        .await
        .unwrap();
}

#[tokio::test]
async fn quic_handshake_and_stream_cross_captured_udp_group() {
    use tokio::net::UdpSocket;
    use tokio_rustls::rustls::{pki_types::PrivatePkcs8KeyDer, RootCertStore};

    let exercise = async {
        let certificate = rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
        let mut roots = RootCertStore::empty();
        roots.add(certificate.cert.der().clone())?;
        let key = PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der());
        let server_config = quinn::ServerConfig::with_single_cert(
            vec![certificate.cert.der().clone()],
            key.into(),
        )?;
        let loopback: SocketAddr = "127.0.0.1:0".parse()?;
        let origin = quinn::Endpoint::server(server_config, loopback)?;
        let destination = origin.local_addr()?;
        let mut client = quinn::Endpoint::client(loopback)?;
        client.set_default_client_config(quinn::ClientConfig::with_root_certificates(Arc::new(
            roots,
        ))?);
        let source = client.local_addr()?;

        // Substitute only the kernel datagram channel. The client connects to
        // this socket while the real QUIC server listens on a different port.
        let ingress = UdpSocket::bind(loopback).await?;
        let original_peer = ingress.local_addr()?;
        let socks = crate::chain_tests::socks_server().await;
        let app = Arc::new(group_app(socks.addr));
        let (send, input) = mpsc::channel(64);
        let (reply, mut output) = mpsc::unbounded_channel();
        let mut tasks = JoinSet::<Result<()>>::new();
        tasks.spawn(udp_flow(
            app,
            Binding::Proxy { tag: "work".into() },
            source,
            destination,
            input,
            move |bytes| reply.send(bytes.to_vec()).map_err(io::Error::other),
        ));
        tasks.spawn(async move {
            let mut buffer = vec![0; 65535];
            loop {
                tokio::select! {
                    datagram = ingress.recv_from(&mut buffer) => {
                        let (size, peer) = datagram?;
                        ensure!(peer == source);
                        send.send(buffer[..size].to_vec()).await?;
                    }
                    Some(bytes) = output.recv() => {
                        ingress.send_to(&bytes, source).await?;
                    }
                }
            }
        });
        let payload = vec![0xa7; 65536];
        let echo = async {
            let conn = origin
                .accept()
                .await
                .context("QUIC endpoint closed")?
                .await?;
            let (mut writer, mut reader) = conn.accept_bi().await?;
            let bytes = reader.read_to_end(payload.len()).await?;
            ensure!(bytes == payload);
            writer.write_all(&bytes).await?;
            writer.finish()?;
            writer.stopped().await?;
            Ok::<_, anyhow::Error>(())
        };
        let request = async {
            let conn = client.connect(original_peer, "localhost")?.await?;
            let (mut writer, mut reader) = conn.open_bi().await?;
            writer.write_all(&payload).await?;
            writer.finish()?;
            ensure!(reader.read_to_end(payload.len()).await? == payload);
            // Keep the connection alive while the peer observes acknowledgement.
            Ok::<_, anyhow::Error>(conn)
        };
        let (_, conn) = tokio::try_join!(echo, request)?;
        ensure!(!socks.targets.lock().unwrap().is_empty());
        conn.close(0u32.into(), b"done");
        Ok::<_, anyhow::Error>(())
    };
    tokio::time::timeout(Duration::from_secs(12), exercise)
        .await
        .unwrap()
        .unwrap();
}
